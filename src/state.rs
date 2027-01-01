//! A timetable with its cost, kept up to date by recomputing only what a change touches.

use std::collections::BTreeMap;

use crate::MOST_TIMES;
use crate::mask::Mask;
use crate::problem::{Cost, EventRule, Group, GroupRule, Lesson, MANDATORY, Places, Price, Problem, ResourceRule};

/// The rules of a problem with their times as bits, and the groups that each event is in.
pub(crate) struct Rules<'a, const W: usize> {
    pub problem: &'a Problem,
    resources: Vec<Vec<(ResourceRule<Mask<W>>, Price)>>,
    events: Vec<Vec<(EventRule<Mask<W>>, Price)>>,
    pub groups: Vec<Group<Mask<W>>>,
    pub groups_of: Vec<Vec<usize>>,
    /// The spread rules, to count their lessons by differences, and those that each event is in.
    spreads: Vec<SpreadRule>,
    /// With how much each event counts.
    spreads_of: Vec<Vec<(u32, i32)>>,
    /// The spread rule of each group, or `NONE`.
    spread_at: Vec<u32>,
    /// Whether the rules of people depend on their rooms.
    moves: bool,
}

const NONE: u32 = u32::MAX;

/// A [`GroupRule::Spread`] or [`GroupRule::Parallel`], looked up by time.
struct SpreadRule {
    /// Whether every time of a lesson counts, or only the first.
    whole: bool,
    /// Whether each set costs one, however far it is from its limits.
    step: bool,
    limits: Vec<(i64, i64)>,
    /// Which of its sets of times each time is in.
    sets_at: Vec<Vec<u32>>,
}

/// How far a count is from its limits. A negative minimum means none, or at least so many.
#[inline]
fn missing(n: i64, min: i64, max: i64) -> i64 {
    if min < 0 { if n == 0 { 0 } else { outside(n, -min, max) } } else { outside(n, min, max) }
}

impl SpreadRule {
    #[inline]
    fn missing(&self, set: usize, count: i32) -> i64 {
        let (min, max) = self.limits[set];
        let missing = missing(i64::from(count), min, max);
        if self.step { missing.min(1) } else { missing }
    }
}

impl<'a, const W: usize> Rules<'a, W> {
    pub fn new(problem: &'a Problem) -> Self {
        let mask = |times: &Vec<usize>| Mask::of(times.iter().copied());
        let groups: Vec<_> = problem
            .groups
            .iter()
            .map(|g| Group { events: g.events.clone(), rule: g.rule.map(mask), price: g.price })
            .collect();
        let mut groups_of = vec![vec![]; problem.events.len()];
        for (g, group) in groups.iter().enumerate() {
            for &event in &group.events {
                if groups_of[event].last() != Some(&g) {
                    groups_of[event].push(g);
                }
            }
        }
        let (mut spreads, mut spreads_of) = (vec![], vec![vec![]; problem.events.len()]);
        let mut spread_at = vec![NONE; groups.len()];
        for (g, group) in problem.groups.iter().enumerate() {
            let people = match &group.rule {
                GroupRule::People(_, _, people) => people.clone(),
                _ => vec![1; group.events.len()],
            };
            let sets: Vec<(&Vec<usize>, i64, i64)> = match &group.rule {
                GroupRule::Spread(sets) | GroupRule::Parallel(sets) => {
                    sets.iter().map(|(t, a, b)| (t, *a, *b)).collect()
                }
                GroupRule::People(sets, max, _) => sets.iter().map(|times| (times, 0, *max)).collect(),
                _ => continue,
            };
            let whole = !matches!(group.rule, GroupRule::Spread(_));
            let step = matches!(group.rule, GroupRule::People(..));
            spread_at[g] = spreads.len() as u32;
            for (&event, &people) in group.events.iter().zip(&people) {
                spreads_of[event].push((spreads.len() as u32, people as i32));
            }
            let mut sets_at = vec![vec![]; problem.times.len()];
            for (i, (times, ..)) in sets.iter().enumerate() {
                Mask::<W>::of(times.iter().copied()).for_each(|time| sets_at[time].push(i as u32));
            }
            spreads.push(SpreadRule {
                whole,
                step,
                limits: sets.iter().map(|(_, min, max)| (*min, *max)).collect(),
                sets_at,
            });
        }
        Self {
            problem,
            spreads,
            spreads_of,
            spread_at,
            moves: (problem.resource_rules.iter().flatten())
                .any(|(rule, _)| matches!(rule, ResourceRule::Moves { .. } | ResourceRule::MoveGaps { .. })),
            resources: problem
                .resource_rules
                .iter()
                .map(|rules| rules.iter().map(|(rule, price)| (rule.map(mask), *price)).collect())
                .collect(),
            events: problem
                .event_rules
                .iter()
                .map(|rules| rules.iter().map(|(rule, price)| (rule.map(mask), *price)).collect())
                .collect(),
            groups,
            groups_of,
        }
    }

    pub fn of_resource(&self, resource: usize) -> &[(ResourceRule<Mask<W>>, Price)] {
        &self.resources[resource]
    }

    pub fn of_event(&self, event: usize) -> &[(EventRule<Mask<W>>, Price)] {
        &self.events[event]
    }
}

/// A lesson in its compact form. A duration of zero marks a free slot, and -1 a missing time or resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    pub event: u32,
    pub duration: u16,
    pub start: i16,
    pub resources: Vec<i32>,
}

impl Placed {
    #[inline]
    pub fn times(&self) -> std::ops::Range<usize> {
        if self.start < 0 { 0..0 } else { self.start as usize..self.start as usize + self.duration as usize }
    }
}

impl From<&Lesson> for Placed {
    fn from(lesson: &Lesson) -> Self {
        Self {
            event: lesson.event as u32,
            duration: lesson.duration as u16,
            start: lesson.start.map_or(-1, |t| t as i16),
            resources: lesson.resources.iter().map(|r| r.map_or(-1, |r| r as i32)).collect(),
        }
    }
}

impl From<&Placed> for Lesson {
    fn from(lesson: &Placed) -> Self {
        Self {
            event: lesson.event as usize,
            duration: lesson.duration as usize,
            start: usize::try_from(lesson.start).ok(),
            resources: lesson.resources.iter().map(|&r| usize::try_from(r).ok()).collect(),
        }
    }
}

/// How far `value` is from the interval.
#[inline]
fn outside(value: i64, min: i64, max: i64) -> i64 {
    (min - value).max(value - max).max(0)
}

/// Which rules are broken: resources, events or groups.
const RESOURCE: usize = 0;
const EVENT: usize = 1;
const GROUP: usize = 2;

/// A mandatory rule that is broken: something of this kind, and its position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sore {
    Resource(usize),
    Event(usize),
    Group(usize),
}

/// The resources, events and groups with a broken mandatory rule, to take one at random without searching.
struct Broken {
    list: Vec<(u8, u32)>,
    position: [Vec<u32>; 3],
}

impl Broken {
    fn update(&mut self, what: usize, item: usize, old: i64, new: i64) {
        match (old >= MANDATORY, new >= MANDATORY) {
            (false, true) => {
                self.position[what][item] = self.list.len() as u32;
                self.list.push((what as u8, item as u32));
            }
            (true, false) => {
                let at = self.position[what][item] as usize;
                self.position[what][item] = NONE;
                self.list.swap_remove(at);
                if let Some(&(what, item)) = self.list.get(at) {
                    self.position[what as usize][item as usize] = at as u32;
                }
            }
            _ => {}
        }
    }
}

/// A moment inside a move, to go back only to there.
#[derive(Clone, Copy)]
pub(crate) struct Mark {
    changes: usize,
    costs: usize,
    total: (i64, f64),
}

/// A list of things to recompute, each at most once.
#[derive(Default)]
struct Pending {
    list: Vec<u32>,
    marked: Vec<bool>,
}

impl Pending {
    fn new(len: usize) -> Self {
        Self { list: vec![], marked: vec![false; len] }
    }

    #[inline]
    fn mark(&mut self, item: usize) -> bool {
        let new = !self.marked[item];
        if new {
            self.marked[item] = true;
            self.list.push(item as u32);
        }
        new
    }

    #[inline]
    fn pop(&mut self) -> Option<usize> {
        let item = self.list.pop()? as usize;
        self.marked[item] = false;
        Some(item)
    }

    fn clear(&mut self) {
        while self.pop().is_some() {}
    }
}

enum Change {
    Shape { slot: u32, duration: u16, start: i16 },
    Resource { slot: u32, role: u32, resource: i32 },
}

pub(crate) struct State<'a, const W: usize> {
    pub rules: &'a Rules<'a, W>,
    /// All slots. Each event has as many as it could ever need.
    pub lessons: Vec<Placed>,
    pub slots_of: Vec<Vec<u32>>,
    pub times: usize,
    /// By resource and time: how many lessons, and the exclusive or of their slots. With one lesson, that is its slot.
    count: Vec<u8>,
    users: Vec<u32>,
    pub busy: Vec<Mask<W>>,
    clashes: Vec<i64>,
    load: Vec<f64>,
    /// The cost by resource, event and group.
    costs: [Vec<i64>; 3],
    pub cost: i64,
    /// Extra weight of the mandatory rules that stay broken, and what it adds now.
    extra: [Vec<f64>; 3],
    pub bias: f64,
    pending: [Pending; 3],
    undo_changes: Vec<Change>,
    undo_costs: Vec<(usize, u32, i64)>,
    undo_total: (i64, f64),
    broken: Broken,
    /// For each spread rule, the lessons that begin in each of its sets of times, and how much it is broken.
    tally: Vec<Vec<i32>>,
    missed: Vec<i64>,
}

impl<'a, const W: usize> State<'a, W> {
    pub fn new(rules: &'a Rules<'a, W>, lessons: &[Placed]) -> Self {
        let problem = rules.problem;
        let (times, resources) = (problem.times.len(), problem.resources.len());
        let mut wanted = vec![0; problem.events.len()];
        for lesson in lessons {
            wanted[lesson.event as usize] += 1;
        }
        let mut slots_of = vec![vec![]; problem.events.len()];
        let mut slots = vec![];
        for (e, event) in problem.events.iter().enumerate() {
            for _ in 0..event.duration.max(wanted[e]) {
                slots_of[e].push(slots.len() as u32);
                let resources = event.roles.iter().map(|r| r.fixed.map_or(-1, |r| r as i32)).collect();
                slots.push(Placed { event: e as u32, duration: 0, start: -1, resources });
            }
        }
        let sizes = [resources, problem.events.len(), rules.groups.len()];
        let mut state = State {
            rules,
            lessons: slots,
            slots_of,
            times,
            count: vec![0; resources * times],
            users: vec![0; resources * times],
            busy: vec![Mask::EMPTY; resources],
            clashes: vec![0; resources],
            load: vec![0.0; resources],
            costs: sizes.map(|n| vec![0; n]),
            cost: 0,
            extra: sizes.map(|n| vec![0.0; n]),
            bias: 0.0,
            pending: sizes.map(Pending::new),
            undo_changes: vec![],
            undo_costs: vec![],
            undo_total: (0, 0.0),
            broken: Broken { list: vec![], position: sizes.map(|n| vec![NONE; n]) },
            tally: rules.spreads.iter().map(|s| vec![0; s.limits.len()]).collect(),
            missed: rules.spreads.iter().map(|s| (0..s.limits.len()).map(|set| s.missing(set, 0)).sum()).collect(),
        };
        let mut used = vec![0; problem.events.len()];
        for lesson in lessons {
            let e = lesson.event as usize;
            let slot = state.slots_of[e][used[e]];
            used[e] += 1;
            state.lessons[slot as usize].clone_from(lesson);
            state.book(slot, true);
        }
        for r in 0..sizes[RESOURCE] {
            state.costs[RESOURCE][r] = state.resource_cost(r);
        }
        for e in 0..sizes[EVENT] {
            state.costs[EVENT][e] = state.event_cost(e);
        }
        for g in 0..sizes[GROUP] {
            state.costs[GROUP][g] = state.group_cost(g);
        }
        for (what, &size) in sizes.iter().enumerate() {
            for item in 0..size {
                state.broken.update(what, item, 0, state.costs[what][item]);
            }
        }
        state.pending.iter_mut().for_each(Pending::clear);
        state.cost = state.costs.iter().flatten().sum();
        state
    }

    /// The lessons without the free slots.
    pub fn placed(&self) -> Vec<Placed> {
        self.lessons.iter().filter(|l| l.duration > 0).cloned().collect()
    }

    #[inline]
    pub fn uses(&self, resource: usize, time: usize) -> u8 {
        self.count[resource * self.times + time]
    }

    /// The only lesson of a resource at a time where it has exactly one, or both, combined, where it has two.
    #[inline]
    pub fn user(&self, resource: usize, time: usize) -> u32 {
        self.users[resource * self.times + time]
    }

    pub fn clashes(&self, resource: usize) -> i64 {
        self.clashes[resource]
    }

    #[inline]
    pub fn resource_is_broken(&self, resource: usize) -> bool {
        self.costs[RESOURCE][resource] >= MANDATORY
    }

    #[inline]
    pub fn event_is_broken(&self, event: usize) -> bool {
        self.costs[EVENT][event] >= MANDATORY
    }

    /// The mandatory cost of a group.
    #[inline]
    pub fn group_breaks(&self, group: usize) -> i64 {
        self.costs[GROUP][group] / MANDATORY
    }

    #[inline]
    pub fn resource_costs(&self, resource: usize) -> bool {
        self.costs[RESOURCE][resource] > 0
    }

    /// Whether the event, or a group that it is in, costs something.
    pub fn event_costs(&self, event: usize) -> bool {
        self.costs[EVENT][event] > 0 || self.rules.groups_of[event].iter().any(|&g| self.costs[GROUP][g] > 0)
    }

    /// Starts a move: from here on, [`State::undo`] goes back.
    pub fn begin(&mut self) {
        self.undo_changes.clear();
        self.undo_costs.clear();
        self.undo_total = (self.cost, self.bias);
    }

    pub fn has_changed(&self) -> bool {
        !self.undo_changes.is_empty()
    }

    pub fn undo(&mut self) {
        self.undo_to(Mark { changes: 0, costs: 0, total: self.undo_total });
    }

    /// This moment. Only right after [`State::settle`] or [`State::begin`].
    pub fn mark(&self) -> Mark {
        Mark { changes: self.undo_changes.len(), costs: self.undo_costs.len(), total: (self.cost, self.bias) }
    }

    /// How many mandatory rules are broken now, counting each resource, event and group once.
    pub fn sores(&self) -> usize {
        self.broken.list.len()
    }

    pub fn sore(&self, at: usize) -> Sore {
        let (what, item) = self.broken.list[at];
        match what as usize {
            RESOURCE => Sore::Resource(item as usize),
            EVENT => Sore::Event(item as usize),
            _ => Sore::Group(item as usize),
        }
    }

    /// Goes back to a moment of this move.
    pub fn undo_to(&mut self, mark: Mark) {
        while self.undo_changes.len() > mark.changes {
            let Some(change) = self.undo_changes.pop() else { break };
            match change {
                Change::Shape { slot, duration, start } => self.apply_shape(slot, duration, start),
                Change::Resource { slot, role, resource } => self.apply_resource(slot, role as usize, resource),
            }
        }
        self.pending.iter_mut().for_each(Pending::clear);
        while self.undo_costs.len() > mark.costs {
            let Some((what, item, cost)) = self.undo_costs.pop() else { break };
            self.broken.update(what, item as usize, self.costs[what][item as usize], cost);
            self.costs[what][item as usize] = cost;
        }
        (self.cost, self.bias) = mark.total;
    }

    pub fn set_shape(&mut self, slot: u32, duration: u16, start: i16) {
        let old = &self.lessons[slot as usize];
        if old.duration == duration && old.start == start {
            return;
        }
        self.undo_changes.push(Change::Shape { slot, duration: old.duration, start: old.start });
        self.apply_shape(slot, duration, start);
    }

    pub fn set_resource(&mut self, slot: u32, role: usize, resource: i32) {
        let old = self.lessons[slot as usize].resources[role];
        if old != resource {
            self.undo_changes.push(Change::Resource { slot, role: role as u32, resource: old });
            self.apply_resource(slot, role, resource);
        }
    }

    fn apply_shape(&mut self, slot: u32, duration: u16, start: i16) {
        if self.lessons[slot as usize].duration > 0 {
            self.book(slot, false);
        }
        let lesson = &mut self.lessons[slot as usize];
        lesson.duration = duration;
        lesson.start = start;
        if duration > 0 {
            self.book(slot, true);
        }
    }

    fn apply_resource(&mut self, slot: u32, role: usize, resource: i32) {
        let lesson = &self.lessons[slot as usize];
        let (event, times, old) = (lesson.event as usize, lesson.times(), lesson.resources[role]);
        let load = self.workload(event, role, lesson.duration);
        self.mark_event(event);
        if self.rules.moves {
            for i in 0..self.lessons[slot as usize].resources.len() {
                if let Ok(who) = usize::try_from(self.lessons[slot as usize].resources[i]) {
                    self.pending[RESOURCE].mark(who);
                }
            }
        }
        if let Ok(old) = usize::try_from(old) {
            self.pending[RESOURCE].mark(old);
            self.load[old] -= load;
            self.occupy(slot, old, times.clone(), false);
        }
        self.lessons[slot as usize].resources[role] = resource;
        if let Ok(new) = usize::try_from(resource) {
            self.pending[RESOURCE].mark(new);
            self.load[new] += load;
            self.occupy(slot, new, times, true);
        }
    }

    #[inline]
    fn workload(&self, event: usize, role: usize, duration: u16) -> f64 {
        let event = &self.rules.problem.events[event];
        f64::from(duration) * event.roles[role].workload / event.duration as f64
    }

    #[inline]
    fn mark_event(&mut self, event: usize) {
        if self.pending[EVENT].mark(event) {
            for &group in &self.rules.groups_of[event] {
                self.pending[GROUP].mark(group);
            }
        }
    }

    /// Adds a lesson to the books, or takes it away.
    #[inline]
    fn book(&mut self, slot: u32, add: bool) {
        let lesson = &self.lessons[slot as usize];
        let (event, duration, times) = (lesson.event as usize, lesson.duration, lesson.times());
        self.mark_event(event);
        let rules = self.rules;
        if !times.is_empty() {
            for &(spread, people) in &rules.spreads_of[event] {
                let rule = &rules.spreads[spread as usize];
                let counted = if rule.whole { times.clone() } else { times.start..times.start + 1 };
                for &set in counted.flat_map(|time| &rule.sets_at[time]) {
                    let count = &mut self.tally[spread as usize][set as usize];
                    let before = rule.missing(set as usize, *count);
                    *count += if add { people } else { -people };
                    self.missed[spread as usize] += rule.missing(set as usize, *count) - before;
                }
            }
        }
        for role in 0..self.lessons[slot as usize].resources.len() {
            let Ok(resource) = usize::try_from(self.lessons[slot as usize].resources[role]) else { continue };
            self.pending[RESOURCE].mark(resource);
            let load = self.workload(event, role, duration);
            self.load[resource] += if add { load } else { -load };
            self.occupy(slot, resource, times.clone(), add);
        }
        let problem = self.rules.problem;
        for &resource in &problem.events[event].tracked {
            self.pending[RESOURCE].mark(resource);
            self.occupy(slot, resource, times.clone(), add);
        }
    }

    #[inline]
    fn occupy(&mut self, slot: u32, resource: usize, times: std::ops::Range<usize>, add: bool) {
        for time in times {
            let at = resource * self.times + time;
            self.users[at] ^= slot;
            if add {
                if self.count[at] == 0 {
                    self.busy[resource].insert(time);
                } else {
                    self.clashes[resource] += 1;
                }
                self.count[at] += 1;
            } else {
                self.count[at] -= 1;
                if self.count[at] == 0 {
                    self.busy[resource].remove(time);
                } else {
                    self.clashes[resource] -= 1;
                }
            }
        }
    }

    /// Recomputes the cost of what the last changes touched.
    pub fn settle(&mut self) -> i64 {
        while let Some(resource) = self.pending[RESOURCE].pop() {
            let cost = self.resource_cost(resource);
            self.record(RESOURCE, resource, cost);
        }
        while let Some(event) = self.pending[EVENT].pop() {
            let cost = self.event_cost(event);
            self.record(EVENT, event, cost);
        }
        while let Some(group) = self.pending[GROUP].pop() {
            let cost = self.group_cost(group);
            self.record(GROUP, group, cost);
        }
        self.cost
    }

    #[inline]
    fn record(&mut self, what: usize, item: usize, cost: i64) {
        let old = self.costs[what][item];
        if cost != old {
            self.undo_costs.push((what, item as u32, old));
            self.broken.update(what, item, old, cost);
            self.cost += cost - old;
            self.bias += (cost / MANDATORY - old / MANDATORY) as f64 * self.extra[what][item];
            self.costs[what][item] = cost;
        }
    }

    /// Mandatory rules that are broken now get `more` weight, and all extra weights fade by the factor `keep`.
    pub fn insist(&mut self, more: f64, keep: f64) {
        self.bias = 0.0;
        for (extra, costs) in self.extra.iter_mut().zip(&self.costs) {
            for (extra, cost) in extra.iter_mut().zip(costs) {
                *extra *= keep;
                let breaks = cost / MANDATORY;
                if breaks > 0 {
                    *extra += more;
                    self.bias += breaks as f64 * *extra;
                }
            }
        }
    }

    fn resource_cost(&self, resource: usize) -> i64 {
        self.rules.of_resource(resource).iter().map(|(r, price)| price.of(self.resource_deviation(resource, r))).sum()
    }

    fn event_cost(&self, event: usize) -> i64 {
        self.rules.of_event(event).iter().map(|(r, price)| price.of(self.event_deviation(event, r))).sum()
    }

    fn group_cost(&self, group: usize) -> i64 {
        let spread = self.rules.spread_at[group];
        let group = &self.rules.groups[group];
        group.price.of(match spread {
            NONE => self.group_deviation(&group.events, &group.rule),
            spread => self.missed[spread as usize],
        })
    }

    /// How much a rule of a resource is broken.
    #[inline]
    pub fn resource_deviation(&self, resource: usize, rule: &ResourceRule<Mask<W>>) -> i64 {
        let busy = &self.busy[resource];
        match rule {
            ResourceRule::NoClashes => self.clashes[resource],
            ResourceRule::Unavailable(times) => busy.and(times).len(),
            ResourceRule::IdleTimes { groups, min, max } => {
                let idle = |group: &Mask<W>| {
                    let used = busy.and(group);
                    used.ends().map_or(0, |(first, last)| (last - first + 1) as i64 - used.len())
                };
                outside(groups.iter().map(idle).sum(), *min, *max)
            }
            ResourceRule::BusyGroups { groups, min, max } => {
                outside(groups.iter().filter(|g| busy.meets(g)).count() as i64, *min, *max)
            }
            ResourceRule::BusyTimes { groups, min, max } => groups
                .iter()
                .map(|g| busy.and(g).len())
                .filter(|&lessons| lessons > 0)
                .map(|lessons| outside(lessons, *min, *max))
                .sum(),
            ResourceRule::Workload { min, max } => {
                // the small number forgives rounding in the sum of the loads
                let load = self.load[resource];
                ((min - load).max(load - max) - 1e-7).ceil().max(0.0) as i64
            }
            ResourceRule::Gaps { days, max } => {
                let gaps = |day: &Mask<W>| {
                    let ends = busy.and(day).ends();
                    ends.map_or(0, |(first, last)| day.without(busy).count_between(first, last))
                };
                (days.iter().map(gaps).sum::<i64>() - max).max(0)
            }
            ResourceRule::LateStarts { days, max } => {
                let (mut late, mut later) = (0, 0);
                for day in days {
                    let Some((first, _)) = busy.and(day).ends() else { continue };
                    let missed = if first == 0 { 0 } else { day.count_between(0, first - 1) };
                    late += i64::from(missed == 1);
                    later += if missed > 1 { missed - 1 } else { 0 };
                }
                later + (late - max).max(0)
            }
            ResourceRule::LastOfDay { event, day_length } => {
                let lesson = &self.lessons[self.slots_of[*event][0] as usize];
                if lesson.start < 0 {
                    return 0;
                }
                let day_end = (lesson.start as usize / day_length + 1) * day_length;
                i64::from((lesson.times().end..day_end).any(|time| busy.has(time)))
            }
            ResourceRule::Span { days, max, spare } => {
                let (mut one_more, mut longer) = (0, 0);
                for day in days {
                    let Some((first, last)) = busy.and(day).ends() else { continue };
                    let span = (last - first + 1) as i64;
                    one_more += i64::from(span == max + 1);
                    longer += i64::from(span > max + 1);
                }
                longer + (one_more - spare).max(0)
            }
            ResourceRule::LongRows { days, max } => {
                let mut rows = 0;
                for day in days {
                    let (mut row, mut last) = (0, usize::MAX);
                    busy.and(day).for_each(|time| {
                        row = if last.wrapping_add(1) == time { row + 1 } else { 1 };
                        rows += i64::from(row == max + 1);
                        last = time;
                    });
                }
                rows
            }
            ResourceRule::DailyGaps { days, max, spare } => {
                let gaps = |day: &Mask<W>| {
                    let ends = busy.and(day).ends();
                    ends.map_or(0, |(first, last)| day.without(busy).count_between(first, last))
                };
                let mut spare = *spare;
                let mut sum = 0;
                for more in days.iter().map(|day| gaps(day) - max).filter(|&more| more > 0) {
                    let forgiven = spare.min(1);
                    spare -= forgiven;
                    sum += more - forgiven;
                }
                sum
            }
            ResourceRule::Rest { nights, min } => {
                let short = |(day, next): &&(Mask<W>, Mask<W>)| {
                    let evening = match (busy.and(day).ends(), day.ends()) {
                        (Some((_, last)), Some((_, end))) => (end - last) as i64,
                        _ => day.len(),
                    };
                    let morning = match (busy.and(next).ends(), next.ends()) {
                        (Some((first, _)), Some((begin, _))) => (first - begin) as i64,
                        _ => next.len(),
                    };
                    evening + morning < *min
                };
                nights.iter().filter(short).count() as i64
            }
            ResourceRule::BothHalves { days, max } => {
                (days.iter().filter(|(a, b)| busy.meets(a) && busy.meets(b)).count() as i64 - max).max(0)
            }
            ResourceRule::Moves { days, max, places } => {
                let mut moves = 0;
                self.each_place(resource, days, places, |before, _| moves += i64::from(before.is_some()));
                (moves - max).max(0)
            }
            ResourceRule::MoveGaps { days, min, places } => {
                let mut short = 0;
                self.each_place(resource, days, places, |before, time| {
                    short += i64::from(before.is_some_and(|before| ((time - before - 1) as i64) < *min));
                });
                short
            }
            ResourceRule::Kinds { days, max, of_event } => {
                let kinds = |day: &Mask<W>| {
                    let mut kinds = 0u64;
                    busy.and(day).for_each(|time| {
                        if self.uses(resource, time) == 1 {
                            kinds |= of_event[self.lessons[self.user(resource, time) as usize].event as usize];
                        }
                    });
                    (i64::from(kinds.count_ones()) - max).max(0)
                };
                days.iter().map(kinds).sum()
            }
        }
    }

    /// Calls `found` each time that a resource arrives at another place than before on that day: with the last time at the
    /// place before, if there was one, and the time now.
    fn each_place(
        &self,
        resource: usize,
        days: &[Mask<W>],
        places: &Places,
        mut found: impl FnMut(Option<usize>, usize),
    ) {
        for day in days {
            let mut now: Option<(i32, usize)> = None;
            self.busy[resource].and(day).for_each(|time| {
                if self.uses(resource, time) != 1 {
                    return;
                }
                let lesson = &self.lessons[self.user(resource, time) as usize];
                let place = places.of(lesson.event as usize, &lesson.resources);
                if place < 0 {
                    return;
                }
                if now.is_none_or(|(before, _)| before != place) {
                    found(now.map(|(_, last)| last), time);
                }
                now = Some((place, time));
            });
        }
    }

    fn lessons_of(&self, event: usize) -> impl Iterator<Item = &Placed> {
        self.slots_of[event].iter().map(|&slot| &self.lessons[slot as usize]).filter(|l| l.duration > 0)
    }

    #[inline]
    fn event_deviation(&self, event: usize, rule: &EventRule<Mask<W>>) -> i64 {
        let lessons = || self.lessons_of(event);
        let timed = || self.lessons_of(event).filter(|l| l.start >= 0);
        let wrong = |lesson: &Placed, role: usize, allowed: &[bool]| {
            usize::try_from(lesson.resources[role]).is_ok_and(|r| !allowed[r])
        };
        match rule {
            EventRule::NeedsTime => lessons().filter(|l| l.start < 0).map(|l| i64::from(l.duration)).sum(),
            EventRule::Lessons { shortest, longest, min, max } => {
                let (mut count, mut wrong) = (0, 0);
                for lesson in lessons() {
                    count += 1;
                    wrong += i64::from(!(*shortest..=*longest).contains(&i64::from(lesson.duration)));
                }
                wrong + outside(count, *min, *max)
            }
            EventRule::LessonsOf { duration, min, max } => {
                outside(lessons().filter(|l| i64::from(l.duration) == *duration).count() as i64, *min, *max)
            }
            EventRule::StartsAt { times, duration } => timed()
                .filter(|l| (*duration == 0 || i64::from(l.duration) == *duration) && !times.has(l.start as usize))
                .map(|l| i64::from(l.duration))
                .sum(),
            EventRule::Starts(times) => timed().filter(|l| !times.has(l.start as usize)).count() as i64,
            EventRule::Inside(times) => timed().map(|l| l.times().filter(|&t| !times.has(t)).count() as i64).sum(),
            EventRule::NeedsResource { role } => {
                lessons().filter(|l| l.resources[*role] < 0).map(|l| i64::from(l.duration)).sum()
            }
            EventRule::Prefers { role, allowed } => {
                lessons().filter(|l| wrong(l, *role, allowed)).map(|l| i64::from(l.duration)).sum()
            }
            EventRule::Room { role, allowed } => {
                lessons().filter(|l| l.resources[*role] < 0 || wrong(l, *role, allowed)).count() as i64
            }
        }
    }

    /// Adds up what each two events with a time break. Only for events with one lesson.
    #[inline]
    fn sum_of_pairs(&self, events: &[usize], broken: impl Fn(usize, usize) -> i64) -> i64 {
        let has_time = |event: usize| self.lessons[self.slots_of[event][0] as usize].start >= 0;
        let mut sum = 0;
        for (i, &a) in events.iter().enumerate().filter(|(_, a)| has_time(**a)) {
            sum += events[..i].iter().filter(|b| has_time(**b)).map(|&b| broken(a, b)).sum::<i64>();
        }
        sum
    }

    fn group_deviation(&self, events: &[usize], rule: &GroupRule<Mask<W>>) -> i64 {
        // the rules of FET are about events with one lesson
        let start = |event: usize| i64::from(self.lessons[self.slots_of[event][0] as usize].start);
        let length = |event: usize| i64::from(self.lessons[self.slots_of[event][0] as usize].duration);
        match rule {
            GroupRule::Spread(groups) => {
                // on the stack, because this runs in every move of most schools
                let (mut starts, mut len) = ([0; MOST_TIMES], 0);
                for lesson in events.iter().flat_map(|&e| self.lessons_of(e)).filter(|l| l.start >= 0).take(MOST_TIMES)
                {
                    starts[len] = lesson.start;
                    len += 1;
                }
                let count = |times: &Mask<W>| starts[..len].iter().filter(|&&t| times.has(t as usize)).count() as i64;
                groups.iter().map(|(times, min, max)| missing(count(times), *min, *max)).sum()
            }
            GroupRule::Parallel(groups) => {
                let count = |times: &Mask<W>| {
                    let lessons = events.iter().flat_map(|&e| self.lessons_of(e));
                    lessons.flat_map(Placed::times).filter(|&t| times.has(t)).count() as i64
                };
                groups.iter().map(|(times, min, max)| missing(count(times), *min, *max)).sum()
            }
            GroupRule::Together => {
                let (mut any, mut all) = (Mask::<W>::EMPTY, Mask::<W>::FULL);
                for &event in events {
                    let used = Mask::of(self.lessons_of(event).flat_map(Placed::times));
                    any = any.or(&used);
                    all = all.and(&used);
                }
                any.without(&all).len()
            }
            GroupRule::SameResource(roles) => {
                let mut seen: Vec<i32> = vec![];
                for &(event, role) in roles {
                    for lesson in self.lessons_of(event) {
                        let resource = lesson.resources[role];
                        if resource >= 0 && !seen.contains(&resource) {
                            seen.push(resource);
                        }
                    }
                }
                seen.len() as i64 - 1
            }
            GroupRule::Order { min, max } => {
                let (first, second) = (events[0], events[1]);
                if self.lessons_of(first).chain(self.lessons_of(second)).any(|l| l.start < 0) {
                    return 0;
                }
                let end = self.lessons_of(first).map(|l| i64::from(l.start) + i64::from(l.duration)).max();
                let begin = self.lessons_of(second).map(|l| i64::from(l.start)).min();
                end.zip(begin).map_or(0, |(end, begin)| outside(begin - end, *min, *max))
            }
            GroupRule::DaysApart { day_length, min } => {
                self.sum_of_pairs(events, |a, b| (min - (start(a) / day_length - start(b) / day_length).abs()).max(0))
            }
            GroupRule::Adjacent { day_length, half_length } => self.sum_of_pairs(events, |a, b| {
                let same_day = start(a) / day_length == start(b) / day_length;
                let same_half = start(a) / half_length == start(b) / half_length;
                let in_a_row = start(a) + length(a) == start(b) || start(b) + length(b) == start(a);
                i64::from(same_day && !(same_half && in_a_row))
            }),
            GroupRule::TwoADay { day_length } => events
                .iter()
                .enumerate()
                .filter(|(i, a)| {
                    let day = start(**a) / day_length;
                    let before = &events[..*i];
                    start(**a) >= 0
                        && before.iter().filter(|b| start(**b) >= 0 && start(**b) / day_length == day).count() >= 2
                })
                .count() as i64,
            GroupRule::People(times, max, people) => {
                let count = |times: &Mask<W>| {
                    let of = |(&event, &people): (&usize, &i64)| {
                        self.lessons_of(event).flat_map(Placed::times).filter(|&t| times.has(t)).count() as i64 * people
                    };
                    events.iter().zip(people).map(of).sum::<i64>()
                };
                times.iter().filter(|times| count(times) > *max).count() as i64
            }
            GroupRule::InARow { day_length, breaks, ordered } => {
                if events.iter().any(|&e| start(e) < 0) {
                    return 0;
                }
                let first = events.iter().map(|&e| start(e)).min().unwrap_or(0);
                let end = events.iter().map(|&e| start(e) + length(e)).max().unwrap_or(0);
                let used: i64 = events.iter().map(|&e| length(e)).sum();
                let pauses = breaks.count_between(first as usize, end as usize - 1);
                i64::from(
                    first / day_length != (end - 1) / day_length
                        || end - first != used + pauses
                        || (*ordered && events.windows(2).any(|two| start(two[0]) > start(two[1]))),
                )
            }
            GroupRule::OrderInDay { day_length } => {
                let (a, b) = (events[0], events[1]);
                let has_time = start(a) >= 0 && start(b) >= 0;
                i64::from(has_time && start(a) / day_length == start(b) / day_length && start(a) + length(a) > start(b))
            }
            GroupRule::DaysNear { day_length, max } => {
                self.sum_of_pairs(events, |a, b| ((start(a) / day_length - start(b) / day_length).abs() - max).max(0))
            }
            GroupRule::GapsBetween { day_length, min } => self.sum_of_pairs(events, |a, b| {
                if start(a) / day_length != start(b) / day_length {
                    return 0;
                }
                let (a, b) = if start(a) <= start(b) { (a, b) } else { (b, a) };
                (start(a) + length(a) + min - start(b)).max(0)
            }),
            GroupRule::SameStarting { day_length, hour } => self.sum_of_pairs(events, |a, b| {
                let part = |e: usize| if *hour { start(e) % day_length } else { start(e) / day_length };
                i64::from(part(a) != part(b))
            }),
            GroupRule::FewPlaces { max, places } => {
                let mut seen: Vec<i32> = vec![];
                for lesson in events.iter().flat_map(|&e| self.lessons_of(e)) {
                    let place = places.of(lesson.event as usize, &lesson.resources);
                    if place >= 0 && !seen.contains(&place) {
                        seen.push(place);
                    }
                }
                (seen.len() as i64 - max).max(0)
            }
            GroupRule::SamePlaceInARow { day_length, places } => {
                let place = |e: usize| places.of(e, &self.lessons[self.slots_of[e][0] as usize].resources);
                self.sum_of_pairs(events, |a, b| {
                    let in_a_row = start(a) + length(a) == start(b) || start(b) + length(b) == start(a);
                    let is_wrong = || {
                        start(a) / day_length == start(b) / day_length
                            && place(a) >= 0
                            && place(b) >= 0
                            && place(a) != place(b)
                    };
                    i64::from(in_a_row && is_wrong())
                })
            }
            GroupRule::SameStart => events[1..].iter().filter(|&&e| start(e) != start(events[0])).count() as i64,
        }
    }

    /// The cost of each kind of rule that is broken.
    pub fn broken(&self) -> Vec<(&'static str, Cost)> {
        let mut by_name: BTreeMap<&'static str, i64> = BTreeMap::new();
        let mut add = |name: &'static str, cost: i64| {
            if cost > 0 {
                *by_name.entry(name).or_default() += cost;
            }
        };
        for r in 0..self.costs[RESOURCE].len() {
            for (rule, price) in self.rules.of_resource(r) {
                add(rule.name(), price.of(self.resource_deviation(r, rule)));
            }
        }
        for e in 0..self.costs[EVENT].len() {
            for (rule, price) in self.rules.of_event(e) {
                add(rule.name(), price.of(self.event_deviation(e, rule)));
            }
        }
        for (g, group) in self.rules.groups.iter().enumerate() {
            add(group.rule.name(), self.costs[GROUP][g]);
        }
        by_name.into_iter().map(|(name, cost)| (name, Cost::unpack(cost))).collect()
    }
}

#[cfg(test)]
impl<const W: usize> State<'_, W> {
    /// Checks what is kept by differences against the same counted from the start.
    pub fn check(&self) {
        for (g, group) in self.rules.groups.iter().enumerate() {
            let counted = group.price.of(self.group_deviation(&group.events, &group.rule));
            assert_eq!(self.costs[GROUP][g], counted, "group {g}");
        }
        let broken: usize = self.costs.iter().flatten().filter(|&&cost| cost >= MANDATORY).count();
        assert_eq!(self.broken.list.len(), broken);
        for (at, &(what, item)) in self.broken.list.iter().enumerate() {
            assert!(self.costs[what as usize][item as usize] >= MANDATORY);
            assert_eq!(self.broken.position[what as usize][item as usize] as usize, at);
        }
    }
}
