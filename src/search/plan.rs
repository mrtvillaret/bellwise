//! What the search may change: which events move together, how they can be split and when they can begin.

use crate::mask::Mask;
use crate::problem::{EventRule, GroupRule, MANDATORY, Price, Problem, ResourceRule};

/// Ways to split an event that are kept, cheapest first.
const MOST_SPLITS: usize = 40;
const MOST_PARTITIONS: usize = 4000;

/// Events that always happen at the same times, and so move together.
pub(super) struct Bundle {
    pub events: Vec<usize>,
    /// Whether it can only be at one time.
    pub fixed: bool,
    /// Bundles of the same class can change places and nothing else changes.
    pub class: usize,
    /// The durations of the lessons, in each way to split the events.
    pub splits: Vec<Vec<u16>>,
    /// Where a lesson can begin, by duration.
    pub starts: Vec<Vec<i16>>,
    /// The same as a table, to look one up.
    pub can_start: Vec<Vec<bool>>,
    /// How many places for resources one lesson fills.
    pub roles: usize,
}

impl Bundle {
    /// When it begins, if it can only be at one time.
    pub fn only_start(&self) -> Option<i16> {
        match (self.fixed, self.splits.as_slice()) {
            (true, [split]) if split.len() == 1 => self.starts[split[0] as usize].first().copied(),
            _ => None,
        }
    }
}

/// A place whose resource the search chooses.
pub(super) struct OpenRole {
    pub event: usize,
    pub role: usize,
    /// The resources that fit. -1 leaves it empty, where that is allowed.
    pub candidates: Vec<i32>,
}

pub(super) struct Plan<const W: usize> {
    pub bundles: Vec<Bundle>,
    pub bundle_of: Vec<usize>,
    pub open: Vec<OpenRole>,
    pub open_of: Vec<Vec<usize>>,
    /// When each resource can never be used.
    pub closed: Vec<Mask<W>>,
    /// The bundles that always use each resource, or are counted by it.
    pub bundles_of: Vec<Vec<usize>>,
}

impl<const W: usize> Plan<W> {
    /// `optional_links` also ties events that only an optional rule wants at the same time.
    pub fn new(problem: &Problem, optional_links: bool) -> Self {
        let (groups, bundle_of) = linked_events(problem, optional_links);
        let closed: Vec<Mask<W>> = (0..problem.resources.len()).map(|r| closed_times(problem, r)).collect();
        let mut bundles: Vec<Bundle> = groups.into_iter().map(|events| bundle(problem, events, &closed)).collect();
        let mut bundles_of = vec![vec![]; problem.resources.len()];
        for (b, bundle) in bundles.iter().enumerate() {
            for resource in resources_of(problem, bundle) {
                bundles_of[resource].push(b);
            }
        }
        propagate(problem, &mut bundles, &bundle_of, &bundles_of);
        for bundle in &mut bundles {
            let table = |starts: &Vec<i16>| {
                let mut table = vec![false; problem.times.len()];
                starts.iter().for_each(|&start| table[start as usize] = true);
                table
            };
            bundle.can_start = bundle.starts.iter().map(table).collect();
        }
        classify(problem, &mut bundles);
        let mut open = vec![];
        let mut open_of = vec![vec![]; problem.events.len()];
        for (e, event) in problem.events.iter().enumerate() {
            for (role, place) in event.roles.iter().enumerate().filter(|(_, place)| place.fixed.is_none()) {
                let candidates = candidates(problem, e, role, place.kind);
                if !candidates.is_empty() {
                    open_of[e].push(open.len());
                    open.push(OpenRole { event: e, role, candidates });
                }
            }
        }
        Self { bundles, bundle_of, open, open_of, closed, bundles_of }
    }
}

/// The groups of events that move together, and the group of each event.
fn linked_events(problem: &Problem, optional_links: bool) -> (Vec<Vec<usize>>, Vec<usize>) {
    fn root(parent: &mut [usize], mut event: usize) -> usize {
        while parent[event] != event {
            parent[event] = parent[parent[event]];
            event = parent[event];
        }
        event
    }
    let mut parent: Vec<usize> = (0..problem.events.len()).collect();
    for group in &problem.groups {
        if group.rule != GroupRule::Together || !(group.price.mandatory || optional_links) {
            continue;
        }
        for pair in group.events.windows(2) {
            if problem.events[pair[0]].duration == problem.events[pair[1]].duration {
                let (a, b) = (root(&mut parent, pair[0]), root(&mut parent, pair[1]));
                parent[a] = b;
            }
        }
    }
    let mut position = vec![usize::MAX; parent.len()];
    let (mut groups, mut group_of): (Vec<Vec<usize>>, Vec<usize>) = (vec![], vec![]);
    for event in 0..parent.len() {
        let root = root(&mut parent, event);
        if position[root] == usize::MAX {
            position[root] = groups.len();
            groups.push(vec![]);
        }
        groups[position[root]].push(event);
        group_of.push(position[root]);
    }
    (groups, group_of)
}

fn closed_times<const W: usize>(problem: &Problem, resource: usize) -> Mask<W> {
    let mut closed = Mask::EMPTY;
    for (rule, price) in &problem.resource_rules[resource] {
        if let (ResourceRule::Unavailable(times), true) = (rule, price.mandatory) {
            closed = closed.or(&Mask::of(times.iter().copied()));
        }
    }
    closed
}

fn bundle<const W: usize>(problem: &Problem, events: Vec<usize>, closed: &[Mask<W>]) -> Bundle {
    let duration = problem.events[events[0]].duration as u16;
    let fixed = events.iter().any(|&e| problem.events[e].fixed_time.is_some());
    let mut splits: Vec<(i64, Vec<u16>)> = if fixed { vec![vec![duration]] } else { ways_to_split(problem, events[0]) }
        .into_iter()
        .map(|split| (events.iter().map(|&e| split_cost(problem, e, &split)).sum(), split))
        .collect();
    splits.sort();
    let best = splits[0].0 / MANDATORY;
    splits.retain(|(cost, _)| cost / MANDATORY == best);
    splits.truncate(MOST_SPLITS);
    Bundle {
        fixed,
        class: 0,
        can_start: vec![],
        splits: splits.into_iter().map(|(_, split)| split).collect(),
        starts: (0..=duration).map(|d| if d == 0 { vec![] } else { starts(problem, &events, d, closed) }).collect(),
        roles: events.iter().map(|&e| problem.events[e].roles.len()).sum(),
        events,
    }
}

/// The resources that a bundle always uses or that count it, each once.
fn resources_of(problem: &Problem, bundle: &Bundle) -> Vec<usize> {
    let events = || bundle.events.iter().map(|&e| &problem.events[e]);
    let fixed = events().flat_map(|event| &event.roles).filter_map(|role| role.fixed);
    let mut all: Vec<usize> = fixed.chain(events().flat_map(|event| event.tracked.iter().copied())).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// A bundle that can only be at one time never moves, and the others cannot be where they would clash with it or too
/// near to it. This may leave only one time to others, and so on.
fn propagate(problem: &Problem, bundles: &mut [Bundle], bundle_of: &[usize], bundles_of: &[Vec<usize>]) {
    let alone: Vec<bool> = (problem.resource_rules.iter())
        .map(|rules| rules.iter().any(|(rule, price)| *rule == ResourceRule::NoClashes && price.mandatory))
        .collect();
    let mut far = vec![vec![]; problem.events.len()];
    for group in &problem.groups {
        if let (GroupRule::DaysApart { day_length, min }, true) = (&group.rule, group.price.mandatory) {
            for &event in &group.events {
                far[event].push((&group.events, *day_length, *min));
            }
        }
    }
    /// Keeps the starts that pass, unless none does.
    fn keep(bundle: &mut Bundle, passes: impl Fn(i16, i16) -> bool) {
        for (duration, starts) in bundle.starts.iter_mut().enumerate() {
            let kept: Vec<i16> = starts.iter().copied().filter(|&start| passes(start, duration as i16)).collect();
            if !kept.is_empty() {
                *starts = kept;
            }
        }
    }
    let mut done = vec![false; bundles.len()];
    loop {
        let only = |b: &Bundle| match b.splits.as_slice() {
            [split] if split.len() == 1 && b.starts[split[0] as usize].len() == 1 => {
                Some((split[0] as i16, b.starts[split[0] as usize][0]))
            }
            _ => None,
        };
        let next = (0..bundles.len()).filter(|&b| !done[b]).find_map(|b| only(&bundles[b]).map(|at| (b, at)));
        let Some((b, (duration, start))) = next else { break };
        done[b] = true;
        bundles[b].fixed = true;
        let end = start + duration;
        for resource in resources_of(problem, &bundles[b]).into_iter().filter(|&r| alone[r]) {
            for &other in bundles_of[resource].iter().filter(|&&other| other != b) {
                if !bundles[other].fixed {
                    keep(&mut bundles[other], |s, d| s >= end || s + d <= start);
                }
            }
        }
        for event in bundles[b].events.clone() {
            for (events, day_length, min) in &far[event] {
                let day = |start: i16| i64::from(start) / day_length;
                for other in events.iter().map(|&e| bundle_of[e]).filter(|&other| other != b) {
                    if !bundles[other].fixed {
                        keep(&mut bundles[other], |s, _| (day(s) - day(start)).abs() >= *min);
                    }
                }
            }
        }
    }
}

/// Numbers the classes of bundles: the same people, rules and possible times.
fn classify(problem: &Problem, bundles: &mut [Bundle]) {
    let mut groups_of = vec![vec![]; problem.events.len()];
    let mut special = vec![false; problem.events.len()];
    for (g, group) in problem.groups.iter().enumerate() {
        for &event in &group.events {
            groups_of[event].push(g);
            special[event] |= matches!(
                group.rule,
                GroupRule::Order { .. }
                    | GroupRule::SameResource(_)
                    | GroupRule::OrderInDay { .. }
                    | GroupRule::InARow { ordered: true, .. }
                    | GroupRule::People(..)
                    | GroupRule::FewPlaces { .. }
                    | GroupRule::SamePlaceInARow { .. }
            );
        }
    }
    for (rule, _) in problem.resource_rules.iter().flatten() {
        if let ResourceRule::LastOfDay { event, .. } = rule {
            special[*event] = true;
        }
        if let ResourceRule::Kinds { of_event, .. } = rule {
            (0..special.len()).filter(|&e| of_event[e] != 0).for_each(|e| special[e] = true);
        }
    }
    let mut classes = std::collections::HashMap::new();
    for (b, bundle) in bundles.iter_mut().enumerate() {
        let is_special = bundle
            .events
            .iter()
            .any(|&e| special[e] || problem.events[e].roles.iter().any(|role| role.fixed.is_none()));
        let mut events: Vec<String> = (bundle.events.iter())
            .map(|&e| {
                let event = &problem.events[e];
                let who: Vec<_> = event.roles.iter().map(|role| (role.fixed, role.workload)).collect();
                format!("{who:?} {:?} {:?} {:?}", event.tracked, groups_of[e], problem.event_rules[e])
            })
            .collect();
        events.sort();
        let key = (is_special.then_some(b), events, bundle.splits.clone(), bundle.starts.clone());
        let next = classes.len();
        bundle.class = *classes.entry(key).or_insert(next);
    }
}

/// Where lessons of this duration can begin: the times that break the fewest mandatory rules of their events.
fn starts<const W: usize>(problem: &Problem, events: &[usize], duration: u16, closed: &[Mask<W>]) -> Vec<i16> {
    let times = problem.times.len();
    let mut broken = vec![];
    let allowed: Vec<Mask<W>> = events
        .iter()
        .flat_map(|&e| &problem.event_rules[e])
        .filter_map(|(rule, price)| match rule {
            EventRule::StartsAt { times, duration: about }
                if price.mandatory && (*about == 0 || *about == i64::from(duration)) =>
            {
                Some(Mask::of(times.iter().copied()))
            }
            _ => None,
        })
        .collect();
    let resources: Vec<usize> =
        events.iter().flat_map(|&e| &problem.events[e].roles).filter_map(|role| role.fixed).collect();
    for start in 0..=times.saturating_sub(duration as usize) {
        if start + duration as usize > times {
            break;
        }
        let forbidden = allowed.iter().filter(|times| !times.has(start)).count();
        let lesson = start..start + duration as usize;
        let absent: usize = resources.iter().map(|&r| lesson.clone().filter(|&time| closed[r].has(time)).count()).sum();
        broken.push(forbidden + absent);
    }
    let least = broken.iter().min().copied().unwrap_or(0);
    (0..broken.len()).filter(|&start| broken[start] == least).map(|start| start as i16).collect()
}

fn candidates(problem: &Problem, event: usize, role: usize, kind: usize) -> Vec<i32> {
    let mut candidates: Vec<i32> = problem.kinds[kind].iter().map(|&r| r as i32).collect();
    let mut may_be_empty = true;
    for (rule, price) in &problem.event_rules[event] {
        match rule {
            EventRule::Prefers { role: about, allowed } if *about == role && price.mandatory => {
                let fitting: Vec<i32> = candidates.iter().copied().filter(|&r| allowed[r as usize]).collect();
                if !fitting.is_empty() {
                    candidates = fitting;
                }
            }
            EventRule::NeedsResource { role: about } if *about == role => may_be_empty = false,
            _ => {}
        }
    }
    if may_be_empty {
        candidates.push(-1);
    }
    candidates
}

/// What the rules about the size of the lessons say of a split.
fn split_cost(problem: &Problem, event: usize, split: &[u16]) -> i64 {
    let outside = |value: usize, min: i64, max: i64| (min - value as i64).max(value as i64 - max).max(0);
    let cost = |(rule, price): &(EventRule<_>, Price)| {
        price.of(match rule {
            EventRule::Lessons { shortest, longest, min, max } => {
                let wrong = split.iter().filter(|&&d| !(*shortest..=*longest).contains(&i64::from(d))).count();
                wrong as i64 + outside(split.len(), *min, *max)
            }
            EventRule::LessonsOf { duration, min, max } => {
                outside(split.iter().filter(|&&d| i64::from(d) == *duration).count(), *min, *max)
            }
            _ => 0,
        })
    };
    problem.event_rules[event].iter().map(cost).sum()
}

/// Ways to split an event: first within what its rules ask for, and any way if few of those fit.
fn ways_to_split(problem: &Problem, event: usize) -> Vec<Vec<u16>> {
    let duration = problem.events[event].duration as u16;
    let (mut shortest, mut longest, mut most) = (1, duration, duration as usize);
    for (rule, _) in &problem.event_rules[event] {
        if let EventRule::Lessons { shortest: s, longest: l, max, .. } = rule {
            shortest = shortest.max(*s as u16);
            longest = longest.min((*l).clamp(0, i64::from(u16::MAX)) as u16);
            most = most.min(*max as usize);
        }
    }
    let mut ways = vec![];
    if shortest <= longest {
        partitions(duration, shortest, longest, most, &mut vec![], &mut ways);
    }
    if ways.len() < MOST_SPLITS {
        partitions(duration, 1, duration, duration as usize, &mut vec![], &mut ways);
    }
    ways.sort();
    ways.dedup();
    ways
}

fn partitions(left: u16, shortest: u16, longest: u16, most: usize, now: &mut Vec<u16>, ways: &mut Vec<Vec<u16>>) {
    if ways.len() > MOST_PARTITIONS {
        return;
    }
    if left == 0 {
        ways.push(now.clone());
        return;
    }
    if now.len() == most {
        return;
    }
    for piece in (shortest..=left.min(longest)).rev() {
        now.push(piece);
        partitions(left - piece, shortest, piece, most, now, ways);
        now.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_respect_the_limits() {
        let mut ways = vec![];
        partitions(5, 1, 2, 3, &mut vec![], &mut ways);
        assert_eq!(ways, [vec![2, 2, 1]]);
        ways.clear();
        partitions(4, 1, 4, 4, &mut vec![], &mut ways);
        assert_eq!(ways.len(), 5);
    }
}
