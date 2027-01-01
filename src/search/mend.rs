//! Mends one broken rule with a chain of moves, where each move breaks a rule and the next one mends that.
//!
//! The usual moves choose a unit and a time without looking at what is wrong. That is fine with many broken rules, but
//! with only a few left almost no move is about them. Here the broken rule says which moves can help, all are tried, and
//! the best is kept even if it breaks another rule. Then the same is done for what it broke, and so on. The idea is the
//! *ejection chains* of school timetabling, for example in KHE by Jeffrey Kingston. Each step swaps two times for all
//! that would clash (a *Kempe chain*), so that classes without free times stay whole.

use super::{Searcher, Unit};
use crate::mask::Mask;
use crate::problem::{GroupRule, MANDATORY, ResourceRule};
use crate::state::Sore;

/// Most moves that are tried for one broken rule.
const MOST_REMEDIES: usize = 48;
/// The lessons on one side of a gap that may all go elsewhere.
const SHORT_SIDE: i64 = 2;

/// A change that could help.
#[derive(Clone, Copy, PartialEq)]
enum Remedy {
    /// A unit begins at another time.
    Time(Unit, i16),
    /// A lesson, one of its roles and another resource for it, at the same time.
    Room(u32, usize, i32),
}

impl<const W: usize> Searcher<'_, W> {
    /// Mends a broken rule, and then what that broke, at most `depth` times. Stops as soon as the whole is better.
    pub(super) fn mend(&mut self, depth: usize) {
        if self.state.sores() == 0 {
            return;
        }
        let target = self.state.sore(self.random.below(self.state.sores()));
        let old: Vec<Sore> = (0..self.state.sores()).map(|i| self.state.sore(i)).filter(|s| *s != target).collect();
        let before = self.value();
        let mut left: Vec<Remedy> = vec![];
        let mut remedies = vec![];
        for _ in 0..depth {
            // only what this chain has to answer for, not the other old errors
            let open: Vec<Sore> =
                (0..self.state.sores()).map(|i| self.state.sore(i)).filter(|s| !old.contains(s)).collect();
            let Some(sore) = self.random.pick(&open) else { return };
            remedies.clear();
            self.remedies(sore, &mut remedies);
            remedies.retain(|remedy| !left.contains(remedy));
            let count = remedies.len();
            for i in 0..count.min(MOST_REMEDIES) {
                let other = i + self.random.below(count - i);
                remedies.swap(i, other);
            }
            remedies.truncate(MOST_REMEDIES);

            let mut best = (f64::MAX, None);
            for &remedy in &remedies {
                for alone in [false, true] {
                    if alone && matches!(remedy, Remedy::Room(..)) {
                        continue;
                    }
                    let mark = self.state.mark();
                    let has_moved = self.apply(remedy, alone);
                    self.tries += 1;
                    if has_moved {
                        self.state.settle();
                        let value = self.value() + self.random.unit() * 0.5 * self.mandatory_weight;
                        if value < best.0 {
                            best = (value, Some((remedy, alone)));
                        }
                    }
                    self.state.undo_to(mark);
                }
            }
            let Some((remedy, alone)) = best.1 else { return };
            left.push(match remedy {
                Remedy::Time(unit, _) => Remedy::Time(unit, self.shape(unit).1),
                Remedy::Room(slot, role, _) => {
                    Remedy::Room(slot, role, self.state.lessons[slot as usize].resources[role])
                }
            });
            self.apply(remedy, alone);
            self.state.settle();
            if self.value() < before {
                return;
            }
        }
    }

    fn apply(&mut self, remedy: Remedy, alone: bool) -> bool {
        match remedy {
            Remedy::Time(unit, to) => self.go(unit, to, alone),
            Remedy::Room(slot, role, room) => {
                self.state.set_resource(slot, role, room);
                true
            }
        }
    }

    /// Every other room for the lessons of a unit, or only for those in this one.
    fn other_rooms(&self, unit: Unit, only: Option<usize>, remedies: &mut Vec<Remedy>) {
        if self.shape(unit).1 < 0 {
            return;
        }
        for &event in &self.plan.bundles[unit.bundle].events {
            let slot = self.slot(event, unit.piece);
            for &open in &self.plan.open_of[event] {
                let open = &self.plan.open[open];
                let now = self.state.lessons[slot as usize].resources[open.role];
                if only.is_some_and(|only| only as i32 != now) {
                    continue;
                }
                let others = open.candidates.iter().filter(|&&room| room != now);
                remedies.extend(others.map(|&room| Remedy::Room(slot, open.role, room)));
            }
        }
    }

    /// Moves a unit alone, or swaps the two times for all that it would clash with. Whether anything moved.
    fn go(&mut self, unit: Unit, to: i16, alone: bool) -> bool {
        let (duration, start) = self.shape(unit);
        if alone || start < 0 {
            self.put(unit, duration, to);
            self.refit(unit);
            return true;
        }
        self.exchange(unit, to, i32::from(duration), 0)
    }

    /// Every other time for a unit, or only those that a test accepts.
    fn anywhere(&self, unit: Unit, remedies: &mut Vec<Remedy>, accepts: impl Fn(i16, i16) -> bool) {
        let bundle = &self.plan.bundles[unit.bundle];
        let (duration, start) = self.shape(unit);
        if bundle.fixed || duration == 0 {
            return;
        }
        let starts = bundle.starts[duration as usize].iter().copied();
        remedies
            .extend(starts.filter(|&to| to != start && accepts(to, duration as i16)).map(|to| Remedy::Time(unit, to)));
    }

    /// The units that use a resource, or that it counts, and can move.
    fn units_of(&self, resource: usize) -> Vec<Unit> {
        let mut units = vec![];
        let mut add = |unit: Unit| {
            if !self.plan.bundles[unit.bundle].fixed && self.shape(unit).0 > 0 && !units.contains(&unit) {
                units.push(unit);
            }
        };
        for &bundle in &self.plan.bundles_of[resource] {
            let pieces = self.state.slots_of[self.plan.bundles[bundle].events[0]].len();
            (0..pieces).for_each(|piece| add(Unit { bundle, piece }));
        }
        if !self.plan.open.is_empty() {
            for (slot, lesson) in self.state.lessons.iter().enumerate() {
                let roles = &self.state.rules.problem.events[lesson.event as usize].roles;
                let is_open = |(r, role): (&i32, &crate::problem::Role)| *r == resource as i32 && role.fixed.is_none();
                if lesson.duration > 0 && lesson.resources.iter().zip(roles).any(is_open) {
                    add(self.owner(slot as u32));
                }
            }
        }
        units
    }

    fn times_of(&self, unit: Unit) -> std::ops::Range<usize> {
        let (duration, start) = self.shape(unit);
        if start < 0 { 0..0 } else { start as usize..start as usize + duration as usize }
    }

    /// The moves that could mend a broken rule.
    fn remedies(&self, sore: Sore, remedies: &mut Vec<Remedy>) {
        match sore {
            Sore::Resource(resource) => self.remedies_of_resource(resource, remedies),
            Sore::Event(event) => {
                let bundle = self.plan.bundle_of[event];
                for piece in 0..self.state.slots_of[event].len() {
                    self.other_rooms(Unit { bundle, piece }, None, remedies);
                    self.anywhere(Unit { bundle, piece }, remedies, |_, _| true);
                }
            }
            Sore::Group(group) => self.remedies_of_group(group, remedies),
        }
    }

    fn remedies_of_resource(&self, resource: usize, remedies: &mut Vec<Remedy>) {
        let units = self.units_of(resource);
        let busy = self.state.busy[resource];
        let covers = |to: i16, d: i16, times: &Mask<W>| (to..to + d).any(|time| times.has(time as usize));
        let inside = |unit: Unit, times: &Mask<W>| self.times_of(unit).any(|time| times.has(time));
        for (rule, price) in self.state.rules.of_resource(resource) {
            if !price.mandatory || price.of(self.state.resource_deviation(resource, rule)) < MANDATORY {
                continue;
            }
            match rule {
                ResourceRule::NoClashes => {
                    let mut twice = Mask::<W>::EMPTY;
                    (0..self.state.times).filter(|&t| self.state.uses(resource, t) > 1).for_each(|t| twice.insert(t));
                    for &unit in units.iter().filter(|&&unit| inside(unit, &twice)) {
                        self.other_rooms(unit, Some(resource), remedies);
                        self.anywhere(unit, remedies, |_, _| true);
                    }
                }
                ResourceRule::Unavailable(times) => {
                    for &unit in units.iter().filter(|&&unit| inside(unit, times)) {
                        self.anywhere(unit, remedies, |to, d| !covers(to, d, times));
                    }
                }
                ResourceRule::Gaps { days, .. } => self.remedies_of_gaps(&units, &busy, days, remedies),
                ResourceRule::IdleTimes { groups, .. } => self.remedies_of_gaps(&units, &busy, groups, remedies),
                ResourceRule::BusyTimes { groups, min, max } => {
                    for times in groups {
                        let lessons = busy.and(times).len();
                        let too_many = lessons > *max;
                        if lessons == 0 || (lessons >= *min && !too_many) {
                            continue;
                        }
                        for &unit in &units {
                            if inside(unit, times) {
                                self.anywhere(unit, remedies, |to, d| !covers(to, d, times));
                            } else if !too_many {
                                self.anywhere(unit, remedies, |to, d| covers(to, d, times));
                            }
                        }
                    }
                }
                ResourceRule::BusyGroups { groups, min, .. } => {
                    let used = |times: &&Mask<W>| busy.meets(times);
                    if (groups.iter().filter(used).count() as i64) < *min {
                        for times in groups.iter().filter(|times| !busy.meets(times)) {
                            units.iter().for_each(|&u| self.anywhere(u, remedies, |to, d| covers(to, d, times)));
                        }
                        continue;
                    }
                    // one with few lessons must become empty, without beginning another
                    let mut elsewhere = Mask::<W>::EMPTY;
                    groups.iter().filter(|times| !busy.meets(times)).for_each(|times| elsewhere = elsewhere.or(times));
                    let least = groups.iter().filter(used).map(|times| busy.and(times).len()).min().unwrap_or(0);
                    for times in groups.iter().filter(|times| busy.meets(times) && busy.and(times).len() <= least + 1) {
                        for &unit in units.iter().filter(|&&unit| inside(unit, times)) {
                            self.anywhere(unit, remedies, |to, d| !covers(to, d, times) && !covers(to, d, &elsewhere));
                        }
                    }
                }
                ResourceRule::DailyGaps { days, .. } => self.remedies_of_gaps(&units, &busy, days, remedies),
                ResourceRule::Moves { .. } | ResourceRule::MoveGaps { .. } => {
                    for &unit in &units {
                        self.other_rooms(unit, None, remedies);
                        self.anywhere(unit, remedies, |_, _| true);
                    }
                }
                ResourceRule::Span { .. }
                | ResourceRule::LongRows { .. }
                | ResourceRule::Rest { .. }
                | ResourceRule::BothHalves { .. }
                | ResourceRule::Kinds { .. }
                | ResourceRule::LateStarts { .. }
                | ResourceRule::LastOfDay { .. }
                | ResourceRule::Workload { .. } => {
                    units.iter().for_each(|&unit| self.anywhere(unit, remedies, |_, _| true));
                }
            }
        }
    }

    /// Fills a gap with a lesson from the beginning or the end of some day, or empties its short side.
    fn remedies_of_gaps(&self, units: &[Unit], busy: &Mask<W>, days: &[Mask<W>], remedies: &mut Vec<Remedy>) {
        let (mut gaps, mut outer, mut short, mut next_to) =
            (Mask::<W>::EMPTY, Mask::<W>::EMPTY, Mask::<W>::EMPTY, Mask::<W>::EMPTY);
        for day in days {
            let Some((first, last)) = busy.and(day).ends() else { continue };
            outer.insert(first);
            outer.insert(last);
            if let Some(before) = (0..first).rev().find(|&time| day.has(time)) {
                next_to.insert(before);
            }
            if let Some(after) = (last + 1..self.state.times).find(|&time| day.has(time)) {
                next_to.insert(after);
            }
            let holes = Mask::<W>::of((first..last).filter(|&time| day.has(time) && !busy.has(time)));
            let Some((hole, last_hole)) = holes.ends() else { continue };
            gaps = gaps.or(&holes);
            for (from, to) in [(first, hole), (last_hole + 1, last + 1)] {
                if busy.and(day).count_between(from, to - 1) <= SHORT_SIDE {
                    (from..to).filter(|&time| busy.has(time)).for_each(|time| short.insert(time));
                }
            }
        }
        let covers = |to: i16, d: i16, times: &Mask<W>| (to..to + d).any(|time| times.has(time as usize));
        for &unit in units {
            let is_in = |times: &Mask<W>| self.times_of(unit).any(|time| times.has(time));
            if is_in(&short) {
                self.anywhere(unit, remedies, |to, d| covers(to, d, &gaps) || covers(to, d, &next_to));
            } else if is_in(&outer) {
                self.anywhere(unit, remedies, |to, d| covers(to, d, &gaps));
            }
        }
    }

    fn remedies_of_group(&self, group: usize, remedies: &mut Vec<Remedy>) {
        let group = &self.state.rules.groups[group];
        let mut units: Vec<Unit> = vec![];
        for &event in &group.events {
            let bundle = self.plan.bundle_of[event];
            for piece in 0..self.state.slots_of[event].len() {
                let unit = Unit { bundle, piece };
                if !units.contains(&unit) {
                    units.push(unit);
                }
            }
        }
        let (GroupRule::Spread(sets) | GroupRule::Parallel(sets)) = &group.rule else {
            let about_rooms = matches!(
                group.rule,
                GroupRule::FewPlaces { .. } | GroupRule::SamePlaceInARow { .. } | GroupRule::SameResource(_)
            );
            for &unit in &units {
                if about_rooms {
                    self.other_rooms(unit, None, remedies);
                }
                if !matches!(group.rule, GroupRule::FewPlaces { .. } | GroupRule::SameResource(_)) {
                    self.anywhere(unit, remedies, |_, _| true);
                }
            }
            return;
        };
        let is_whole = matches!(group.rule, GroupRule::Parallel(_));
        let counts = |start: i16, duration: u16, times: &Mask<W>| {
            let end = start + if is_whole { duration as i16 } else { 1 };
            start >= 0 && (start..end).any(|time| times.has(time as usize))
        };
        let begins = |unit: Unit, times: &Mask<W>| {
            let (duration, start) = self.shape(unit);
            counts(start, duration, times)
        };
        for (times, min, max) in sets {
            let count = units.iter().filter(|&&unit| begins(unit, times)).count() as i64;
            let too_few = count < min.abs() && (*min >= 0 || count > 0);
            if !too_few && count <= *max {
                continue;
            }
            for &unit in &units {
                let duration = self.shape(unit).0;
                if !begins(unit, times) {
                    if too_few {
                        self.anywhere(unit, remedies, |to, _| counts(to, duration, times));
                    }
                } else if !too_few || *min < 0 {
                    self.anywhere(unit, remedies, |to, _| !counts(to, duration, times));
                }
            }
        }
    }
}
