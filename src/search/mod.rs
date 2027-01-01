//! The search: simulated annealing in several threads, and a repair for the mandatory rules that resist it.
//!
//! 1. **Race.** Each thread anneals with another scale of temperatures for a fifth of the time. The best scale wins.
//! 2. **Main.** All threads anneal again around that scale. If the race already met every mandatory rule, this takes the
//!    rest of the time.
//! 3. **Repair.** Otherwise, and if some mandatory rule is still broken, the threads look only for a valid timetable.
//! 4. **Polish.** The rest of the time improves the optional rules of the best timetables.
//!
//! With [`Options::strict`], for schools where the mandatory rules are the hard part, the second and the third are
//! replaced by **striving**: annealing again and again only around the temperatures where the last mandatory rules get
//! solved, with [`Move::Mend`] and with the best timetables shared by all threads.

mod mend;
mod moves;
mod plan;
mod random;
mod rebuild;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use crate::Options;
use crate::problem::{Lesson, MANDATORY, Problem};
use crate::state::{Placed, Rules, Sore, State};
use moves::Move;
use plan::Plan;
use random::Random;
use rebuild::Memory;

const RACE_END: f64 = 0.2;
const MAIN_END: f64 = 0.45;
/// After this, one valid timetable is enough to stop the repair. Before, the repair waits for a second one.
const REPAIR_ENOUGH: f64 = 0.8;
const REPAIR_END: f64 = 0.94;

/// First and last temperature, and the weight of a mandatory rule, before scaling.
const HOT: f64 = 10.0;
const COLD: f64 = 0.2;
const MANDATORY_WEIGHT: f64 = 10.0;
/// In the last quarter of an annealing, the weight of mandatory rules grows up to this many times more.
const LATE_LIFT: f64 = 6.0;
const LIFT_FROM: f64 = 0.75;

/// Settings that each thread has different, because no single one is best for every school.
#[derive(Clone, Copy)]
struct Lane {
    /// How often it swaps two times, against 34 for a new time.
    chain: usize,
    /// Which part of those swaps are of whole stretches of time.
    window: f64,
    /// How often it moves a broken unit and those in its way, while a mandatory rule is broken.
    eject: f64,
    /// Longest chain of [`Move::Mend`].
    depth: usize,
}

const LANES: [Lane; 6] = [
    Lane { chain: 60, window: 0.5, eject: 0.0, depth: 6 },
    Lane { chain: 22, window: 0.5, eject: 0.05, depth: 6 },
    Lane { chain: 60, window: 0.8, eject: 0.0, depth: 6 },
    Lane { chain: 150, window: 0.8, eject: 0.02, depth: 6 },
    Lane { chain: 60, window: 0.5, eject: 0.0, depth: 6 },
    Lane { chain: 22, window: 0.5, eject: 0.05, depth: 6 },
];
/// The share of [`Lane::eject`] in the repair and after it.
const REPAIR_EJECT: [f64; 6] = [0.0, 0.05, 0.02, 0.05, 0.1, 0.0];

/// Scales of the race, when all events move alone and when optional links make a second plan.
const RACE_SCALES: [f64; 6] = [0.5, 1.0, 2.0, 4.0, 10.0, 25.0];
const RACE_SCALES_BY_PAIRS: [f64; 6] = [0.7, 0.7, 2.5, 2.5, 9.0, 9.0];
/// Around the scale that won, and the weight of mandatory rules there.
const MAIN_SCALES: [f64; 6] = [0.7, 0.5, 1.0, 0.7, 0.35, 1.4];
const MAIN_WEIGHTS: [f64; 6] = [2.0, 4.0, 1.0, 1.0, 4.0, 1.0];
/// These threads repair by annealing, and the others by rebuilding.
const ANNEALING_REPAIR: [usize; 2] = [2, 4];
/// The mandatory weight divided by the temperature, in the repair by annealing.
const REPAIR_COOLING: [f64; 6] = [4.0, 6.0, 8.0, 5.0, 7.0, 10.0];
/// Which of the best timetables each thread goes on from.
const FROM: [usize; 6] = [0, 1, 2, 0, 1, 0];
/// Striving ends here if no thread has a valid timetable, and its race is shorter.
const STRICT_RACE_END: f64 = 0.05;
const STRICT_END: f64 = 0.97;
/// In striving, a broken mandatory rule weighs one, and an optional cost of one weighs this.
const STRICT_OPTIONAL: f64 = 0.0004;
/// The settings of striving that each thread has different.
struct Strife {
    /// First and last temperature.
    hot: f64,
    cold: f64,
    /// How many annealings fit in the whole time.
    rounds: f64,
    /// How much weight a rule gains while it stays broken.
    insistence: f64,
    /// The moves tried by [`Move::Mend`], for each move of the others.
    mend: f64,
    depth: usize,
    /// How often a move is about a unit that has had broken rules often.
    focus: f64,
}
/// How many steps pass between two looks at which rules are broken, and how much of the older looks is kept.
const LOOK: u64 = 1024;
const LOOK_KEEP: f32 = 0.9995;
/// A unit that has had broken rules often is the one with most of them, out of so many.
const HEATS: usize = 6;
const STRIFE: [Strife; 6] = [
    Strife { hot: 0.30, cold: 0.09, rounds: 4.0, insistence: 0.0, mend: 0.5, depth: 6, focus: 0.3 },
    Strife { hot: 0.20, cold: 0.10, rounds: 12.0, insistence: 0.1, mend: 1.0, depth: 10, focus: 0.5 },
    Strife { hot: 0.25, cold: 0.08, rounds: 2.0, insistence: 0.0, mend: 0.2, depth: 4, focus: 0.0 },
    Strife { hot: 0.16, cold: 0.10, rounds: 25.0, insistence: 0.2, mend: 1.0, depth: 6, focus: 0.5 },
    Strife { hot: 0.25, cold: 0.10, rounds: 8.0, insistence: 0.05, mend: 0.5, depth: 8, focus: 0.2 },
    Strife { hot: 0.18, cold: 0.12, rounds: 25.0, insistence: 0.1, mend: 2.0, depth: 15, focus: 0.6 },
];
/// How often a round of striving goes on from the thread's own timetable, and not from one of any thread.
const OWN: f64 = 0.6;
/// How often a worse timetable takes the place of the thread's own, so that it does not stay in one place.
const FORGET: f64 = 0.3;

/// First temperature of the polish, after a repair and without one.
const POLISH_AFTER_REPAIR: [f64; 6] = [0.05, 0.1, 0.2, 0.3, 0.05, 0.5];
const POLISH: [f64; 6] = [1.0, 0.1, 0.5, 1.0, 0.3, 1.0];

/// A lesson of a bundle: it moves as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unit {
    bundle: usize,
    piece: usize,
}

/// The time since the start of the whole search.
#[derive(Clone, Copy)]
struct Clock(Instant);

impl Clock {
    fn seconds(self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}

/// How the threads of the repair know when to stop.
#[derive(Clone, Copy)]
struct Finish<'a> {
    /// How many threads have a valid timetable.
    valid: &'a AtomicUsize,
    /// From this second on, one is enough.
    enough: f64,
}

struct Searcher<'a, const W: usize> {
    state: State<'a, W>,
    plan: &'a Plan<W>,
    random: Random,
    clock: Clock,
    end: f64,
    lane: Lane,
    /// The bundles that can move.
    live: Vec<usize>,
    best: i64,
    best_lessons: Vec<Placed>,
    mandatory_weight: f64,
    optional_weight: f64,
    /// How much weight a mandatory rule gains while it stays broken.
    insistence: f64,
    finish: Option<Finish<'a>>,
    /// How many moves [`Move::Mend`] may try, for each move of the others, and how many it has tried.
    mend_share: f64,
    tries: u64,
    /// How often a move is about a unit with much heat, and the heat of each bundle: its broken rules, the last ones more.
    focus: f64,
    heat: Vec<f32>,
    /// Whether the weight of mandatory rules grows at the end of an annealing.
    lifts: bool,
}

impl<'a, const W: usize> Searcher<'a, W> {
    /// A searcher at a greedy timetable.
    fn new(rules: &'a Rules<'a, W>, plan: &'a Plan<W>, lane: usize, seed: u64, clock: Clock, end: f64) -> Self {
        let problem = rules.problem;
        let mut lessons = vec![];
        for bundle in &plan.bundles {
            for &e in &bundle.events {
                let event = &problem.events[e];
                lessons.extend(bundle.splits[0].iter().map(|&duration| Placed {
                    event: e as u32,
                    duration,
                    start: event.fixed_time.map_or_else(|| bundle.only_start().unwrap_or(-1), |t| t as i16),
                    resources: event.roles.iter().map(|r| r.fixed.map_or(-1, |r| r as i32)).collect(),
                }));
            }
        }
        let mut searcher = Self {
            state: State::new(rules, &lessons),
            plan,
            random: Random::new(seed),
            clock,
            end,
            lane: LANES[lane % LANES.len()],
            live: (0..plan.bundles.len()).filter(|&b| !plan.bundles[b].fixed).collect(),
            best: i64::MAX,
            best_lessons: vec![],
            mandatory_weight: 1.0,
            optional_weight: 1.0,
            insistence: 0.0,
            finish: None,
            mend_share: 0.0,
            tries: 0,
            focus: 0.0,
            heat: vec![0.0; plan.bundles.len()],
            lifts: true,
        };
        searcher.construct();
        searcher
    }

    /// Goes on from a timetable that another searcher left. Both must follow the same plan.
    fn resume(&mut self, lessons: &[Placed]) {
        self.state = State::new(self.state.rules, lessons);
        self.best = self.state.cost;
        self.best_lessons = self.state.placed();
        crate::progress::tell(self.best, || self.best_lessons.iter().map(Lesson::from).collect());
    }

    fn value(&self) -> f64 {
        let (mandatory, optional) = (self.state.cost / MANDATORY, self.state.cost % MANDATORY);
        (mandatory as f64 + self.state.bias) * self.mandatory_weight + optional as f64 * self.optional_weight
    }

    fn remember_best(&mut self) {
        if self.state.cost < self.best {
            self.best = self.state.cost;
            self.best_lessons = self.state.placed();
            crate::progress::tell(self.best, || self.best_lessons.iter().map(Lesson::from).collect());
        }
    }

    /// Whether to stop at this second.
    fn is_over(&self, now: f64) -> bool {
        now >= self.end
            || self.finish.is_some_and(|finish| match finish.valid.load(Relaxed) {
                0 => false,
                1 => now >= finish.enough,
                _ => true,
            })
    }

    /// Places every lesson at its cheapest time, those with the fewest choices first, and then the resources.
    fn construct(&mut self) {
        let plan = self.plan;
        let mut order: Vec<(f64, Unit)> = vec![];
        for i in 0..self.live.len() {
            let bundle = &plan.bundles[self.live[i]];
            for (piece, &duration) in bundle.splits[0].iter().enumerate() {
                let ease = bundle.starts[duration as usize].len() as f64 * 0.2
                    - f64::from(duration) * 3.0
                    - bundle.roles as f64
                    + self.random.unit() * 2.0;
                order.push((ease, Unit { bundle: self.live[i], piece }));
            }
        }
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, unit) in order {
            let (duration, _) = self.shape(unit);
            let starts = &plan.bundles[unit.bundle].starts[duration as usize];
            let best = self.cheapest(starts, 60, |s, start| s.put(unit, duration, start));
            if let Some(best) = best {
                self.put(unit, duration, best);
                self.state.settle();
            }
        }
        for open in &plan.open {
            for piece in 0..self.state.slots_of[open.event].len() {
                let slot = self.slot(open.event, piece);
                if self.state.lessons[slot as usize].duration == 0 {
                    continue;
                }
                let best = self.cheapest(&open.candidates, 80, |s, r| s.state.set_resource(slot, open.role, r));
                if let Some(best) = best {
                    self.state.set_resource(slot, open.role, best);
                    self.state.settle();
                }
            }
        }
    }

    /// The choice that costs least, among at most `most` of them.
    fn cheapest<T: Copy>(&mut self, choices: &[T], most: usize, apply: impl Fn(&mut Self, T)) -> Option<T> {
        if choices.is_empty() {
            return None;
        }
        let step = choices.len().div_ceil(most);
        let skip = self.random.below(step);
        let mut best = (f64::MAX, None);
        for &choice in choices.iter().skip(skip).step_by(step) {
            self.state.begin();
            apply(self, choice);
            self.state.settle();
            let value = self.value() + self.random.unit() * 0.5;
            if value < best.0 {
                best = (value, Some(choice));
            }
            self.state.undo();
        }
        self.state.begin();
        best.1
    }

    /// The size of a small change of the optional cost here. Temperatures are relative to it.
    fn measure_scale(&mut self) -> f64 {
        const SAMPLE: [Move; 5] = [Move::Retime, Move::Swap, Move::Retime, Move::Reshape, Move::Reassign];
        let mut changes = vec![];
        for i in 0..6000 {
            self.state.begin();
            self.try_move(SAMPLE[i % SAMPLE.len()]);
            if !self.state.has_changed() {
                continue;
            }
            let before = self.state.cost % MANDATORY;
            let after = self.state.settle() % MANDATORY;
            if before != after {
                changes.push(before.abs_diff(after));
            }
            self.state.undo();
        }
        changes.sort_unstable();
        let small = if changes.is_empty() { 1 } else { changes[(changes.len() - 1) / 10] };
        (small as f64 * 0.17).clamp(0.2, 5000.0)
    }

    /// How often each kind of move is tried, added up.
    fn move_shares(&self) -> [(usize, Move); 6] {
        let can_reshape = self.live.iter().any(|&b| self.plan.bundles[b].splits.len() > 1);
        let can_reassign = !self.plan.open.is_empty();
        let moves = !self.live.is_empty();
        let mut shares = [
            (if moves { 34 } else { 0 }, Move::Retime),
            (if moves { 24 } else { 0 }, Move::Swap),
            (if moves { self.lane.chain } else { 0 }, Move::Chain),
            (if moves && can_reshape { 10 } else { 0 }, Move::Reshape),
            (if can_reassign { 40 } else { 0 }, Move::Reassign),
            (if moves { 4 } else { 0 }, Move::RetimeTwice),
        ];
        let mut sum = 0;
        for (share, _) in &mut shares {
            sum += *share;
            *share = sum;
        }
        shares
    }

    /// Simulated annealing from the temperature `hot` to `cold`, from now to the end.
    fn anneal(&mut self, hot: f64, cold: f64) {
        let shares = self.move_shares();
        self.remember_best();
        let total = shares[shares.len() - 1].0;
        if total == 0 {
            return; // nothing can move
        }
        let from = self.clock.seconds();
        let weight = self.mandatory_weight;
        let mut value = self.value();
        let mut temperature = hot;
        let mut others = 0u64;
        self.tries = 0;
        for step in 0u64.. {
            if step % 128 == 0 {
                let now = self.clock.seconds();
                let is_repaired = self.finish.is_some() && self.best < MANDATORY;
                if self.is_over(now) || self.best == 0 || is_repaired {
                    break;
                }
                let progress = (now - from) / (self.end - from);
                temperature = hot * (cold / hot).powf(progress);
                if self.lifts && progress > LIFT_FROM && step % 8192 == 0 {
                    let lift = LATE_LIFT * (progress - LIFT_FROM) / (1.0 - LIFT_FROM);
                    self.mandatory_weight = weight * (1.0 + lift);
                    value = self.value();
                }
            }
            if self.insistence > 0.0 && step % 8192 == 8191 {
                self.state.insist(self.insistence, 0.95);
                value = self.value();
            }
            if self.focus > 0.0 && step % LOOK == 0 {
                self.look();
            }
            let pick = self.random.below(total);
            let mut kind = shares.iter().find(|(share, _)| pick < *share).map_or(Move::Retime, |(_, kind)| *kind);
            if self.lane.eject > 0.0 && self.state.cost >= MANDATORY && self.random.unit() < self.lane.eject {
                kind = Move::Eject;
            }
            others += 1;
            if self.state.sores() > 0 && (self.tries as f64) < others as f64 * self.mend_share {
                kind = Move::Mend;
            }
            self.state.begin();
            self.try_move(kind);
            if !self.state.has_changed() {
                continue;
            }
            self.state.settle();
            let new = self.value();
            if new <= value || self.random.unit() < ((value - new) / temperature).exp() {
                value = new;
                self.remember_best();
            } else {
                self.state.undo();
            }
        }
    }

    /// Warms the units of the rules that are broken now.
    fn look(&mut self) {
        self.heat.iter_mut().for_each(|heat| *heat *= LOOK_KEEP);
        for i in 0..self.state.sores() {
            match self.state.sore(i) {
                Sore::Event(event) => self.heat[self.plan.bundle_of[event]] += 1.0,
                Sore::Resource(resource) => {
                    let bundles = &self.plan.bundles_of[resource];
                    bundles.iter().for_each(|&bundle| self.heat[bundle] += 1.0 / bundles.len() as f32);
                }
                Sore::Group(group) => {
                    let events = &self.state.rules.groups[group].events;
                    for &event in events {
                        self.heat[self.plan.bundle_of[event]] += 1.0 / events.len() as f32;
                    }
                }
            }
        }
    }

    /// Looks only for a valid timetable, and tells the other threads if it finds one.
    fn repair(&mut self, lane: usize, finish: Finish<'a>) {
        self.finish = Some(finish);
        if ANNEALING_REPAIR.contains(&(lane % 6)) {
            let temperature = self.mandatory_weight / REPAIR_COOLING[lane % 6];
            self.anneal(temperature, temperature);
        } else {
            self.repair_by_rebuilding();
        }
        if self.best < MANDATORY {
            finish.valid.fetch_add(1, Relaxed);
        }
    }

    /// Anneals again and again from the timetables of all threads, until one is valid or the time is over.
    fn strive(&mut self, lane: usize, finish: Finish<'a>, pool: &Mutex<Vec<Shared>>, verbose: bool) {
        let strife = &STRIFE[lane % STRIFE.len()];
        let (from, end) = (self.clock.seconds(), self.end);
        self.finish = Some(finish);
        self.mandatory_weight = 1.0;
        self.optional_weight = STRICT_OPTIONAL;
        self.insistence = strife.insistence;
        self.mend_share *= strife.mend;
        self.lane.depth = strife.depth;
        self.focus = strife.focus;
        self.lifts = false;
        let round = ((end - from) / strife.rounds).max(1.0);
        while !self.is_over(self.clock.seconds()) {
            if let Some(start) = self.pick_shared(lane, pool) {
                self.resume(&start);
            }
            let before = self.best / MANDATORY;
            self.end = end.min(self.clock.seconds() + round);
            self.anneal(strife.hot, strife.cold);
            self.end = end;
            // where this round ended is shared even if it is worse than where it began: it is another place
            let (cost, lessons) = if self.best / MANDATORY < before {
                (self.best, self.best_lessons.clone())
            } else {
                (self.state.cost, self.state.placed())
            };
            if verbose {
                let errors = cost / MANDATORY;
                eprintln!("{:7.0} s  thread {lane}: from {before} to {errors} broken rules", self.clock.seconds());
            }
            let forgets = self.random.unit() < FORGET;
            if let Ok(mut pool) = pool.lock() {
                // the one from before is only useful while it is the best
                pool.retain(|shared| shared.lane.is_some() || shared.cost < cost);
                let least = pool.iter().map(|shared| shared.cost).min().unwrap_or(i64::MAX);
                match pool.iter_mut().find(|shared| shared.lane == Some(lane)) {
                    Some(own) if cost <= own.cost || (forgets && own.cost > least) => {
                        (own.cost, own.lessons) = (cost, lessons)
                    }
                    Some(_) => {}
                    None => pool.push(Shared { cost, lessons, lane: Some(lane) }),
                }
            }
            if self.best < MANDATORY {
                finish.valid.fetch_add(1, Relaxed);
                break;
            }
        }
    }

    fn pick_shared(&mut self, lane: usize, pool: &Mutex<Vec<Shared>>) -> Option<Vec<Placed>> {
        let pool = pool.lock().ok()?;
        let own = pool.iter().find(|shared| shared.lane == Some(lane));
        let chosen = match own {
            Some(own) if self.random.unit() < OWN => own,
            _ if pool.is_empty() => return None,
            _ => &pool[self.random.below(pool.len())],
        };
        Some(chosen.lessons.clone())
    }

    /// Rebuilds, and anneals for half a second when that leaves a rule broken.
    fn repair_by_rebuilding(&mut self) {
        let mut memory = Memory::new();
        let (end, temperature) = (self.end, self.mandatory_weight / 6.0);
        while self.best >= MANDATORY && !self.is_over(self.clock.seconds()) {
            self.rebuild(&mut memory);
            if self.best < MANDATORY {
                break;
            }
            self.end = end.min(self.clock.seconds() + 0.5);
            self.anneal(temperature, temperature);
            self.end = end;
        }
    }
}

/// What a thread found, and the plan it followed: a timetable can only be resumed with the same plan.
struct Found {
    cost: i64,
    lessons: Vec<Placed>,
    plan: usize,
}

/// A timetable that striving threads share: one for each thread, and one from before.
struct Shared {
    cost: i64,
    lessons: Vec<Placed>,
    lane: Option<usize>,
}

/// Runs one search per thread and returns the best first.
fn in_threads(threads: usize, search: impl Fn(usize) -> Found + Sync) -> Vec<Found> {
    let mut found: Vec<Found> = std::thread::scope(|scope| {
        let search = &search;
        let handles: Vec<_> = (0..threads).map(|lane| scope.spawn(move || search(lane))).collect();
        handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
    });
    found.sort_by_key(|f| f.cost);
    found
}

/// Searches for the best timetable.
///
/// `known` may have starts to begin with, by event.
pub(crate) fn search<const W: usize>(problem: &Problem, options: &Options, known: &[Option<usize>]) -> Vec<Lesson> {
    let clock = Clock(Instant::now());
    let rules = &Rules::<W>::new(problem);
    let plans = &[Plan::new(problem, false), Plan::new(problem, true)];
    let same_plans = plans[0].bundles.len() == plans[1].bundles.len();
    let (threads, seconds) = (options.threads.max(1), options.seconds);
    let seed = |phase: u64, lane: usize| options.seed.wrapping_mul(1000) + phase * 100 + lane as u64 + 1;

    let fresh = |phase: u64, lane: usize, scale: f64, plan: usize, weight: f64, end: f64| -> Found {
        let mut searcher = Searcher::new(rules, &plans[plan], lane, seed(phase, lane), clock, end);
        let scale = scale * searcher.measure_scale();
        searcher.mandatory_weight = MANDATORY_WEIGHT * scale * weight;
        searcher.anneal(HOT * scale, COLD * scale);
        Found { cost: searcher.best, lessons: searcher.best_lessons, plan }
    };

    // a timetable to go on from, if there is one
    let begun = |lane: usize| {
        let searcher = Searcher::new(rules, &plans[0], lane, seed(0, lane), clock, seconds);
        let mut lessons = searcher.state.placed();
        for lesson in &mut lessons {
            let bundle = &plans[0].bundles[plans[0].bundle_of[lesson.event as usize]];
            if let Some(start) = known.get(lesson.event as usize).copied().flatten().map(|start| start as i16)
                && bundle.starts[lesson.duration as usize].contains(&start)
            {
                lesson.start = start;
            }
        }
        Found { cost: State::new(rules, &lessons).cost, lessons, plan: 0 }
    };
    let race_end = if options.strict { STRICT_RACE_END } else { RACE_END };

    let race_scale = |lane: usize| {
        if same_plans { (RACE_SCALES[lane % 6], 0) } else { (RACE_SCALES_BY_PAIRS[lane % 6], lane & 1) }
    };
    let race: Vec<(usize, Found)> = if known.iter().any(Option::is_some) {
        vec![(0, begun(0))]
    } else {
        let mut found: Vec<(usize, Found)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|lane| {
                    let (scale, plan) = race_scale(lane);
                    scope.spawn(move || (lane, fresh(1, lane, scale, plan, 1.0, seconds * race_end)))
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        });
        found.sort_by_key(|(_, f)| f.cost);
        found
    };
    let Some((winner, first)) = race.into_iter().next() else { return vec![] };
    let (scale, plan) = race_scale(winner);

    let is_tight = first.cost >= MANDATORY;
    let main_end = if is_tight { seconds * MAIN_END } else { seconds };
    if options.verbose {
        eprintln!("{:7.0} s  start: {} broken rules", clock.seconds(), first.cost / MANDATORY);
    }
    let is_strict = is_tight && options.strict;
    let mut found = in_threads(if is_strict { 0 } else { threads }, |lane| {
        let i = lane % 6;
        let plan = if !same_plans && i == 3 { 1 - plan } else { plan };
        fresh(2, lane, scale * MAIN_SCALES[i], plan, MAIN_WEIGHTS[i], main_end)
    });
    found.push(first);
    found.sort_by_key(|f| f.cost);

    if is_tight {
        let was_valid = found[0].cost < MANDATORY;
        if is_strict {
            let begun = Shared { cost: found[0].cost, lessons: found[0].lessons.clone(), lane: None };
            let pool = &Mutex::new(vec![begun]);
            let valid = &AtomicUsize::new(0);
            let strive_plan = found[0].plan;
            let strove = in_threads(threads, |lane| {
                let end = seconds * if options.first { 1.0 } else { STRICT_END };
                let mut searcher = Searcher::new(rules, &plans[strive_plan], lane, seed(5, lane), clock, end);
                searcher.mend_share = options.mend;
                searcher.strive(lane, Finish { valid, enough: 0.0 }, pool, options.verbose);
                Found { cost: searcher.best, lessons: searcher.best_lessons, plan: strive_plan }
            });
            found.extend(strove);
            if let Ok(mut pool) = pool.lock() {
                found.extend(pool.drain(..).map(|s| Found { cost: s.cost, lessons: s.lessons, plan: strive_plan }));
            }
            found.sort_by_key(|f| f.cost);
            if options.first {
                return found[0].lessons.iter().map(Lesson::from).collect();
            }
        } else if !was_valid {
            let valid = &AtomicUsize::new(0);
            let finish = Finish { valid, enough: seconds * REPAIR_ENOUGH };
            let repaired = in_threads(threads, |lane| {
                let from = &found[FROM[lane % 6].min(found.len() - 1)];
                let end = seconds * REPAIR_END;
                let mut searcher = Searcher::new(rules, &plans[from.plan], lane, seed(3, lane), clock, end);
                searcher.mandatory_weight = MANDATORY_WEIGHT * scale * searcher.measure_scale();
                searcher.resume(&from.lessons);
                searcher.lane.eject = REPAIR_EJECT[lane % 6];
                searcher.optional_weight = 0.01;
                searcher.insistence = 0.2;
                searcher.repair(lane, finish);
                Found { cost: searcher.best, lessons: searcher.best_lessons, plan: from.plan }
            });
            found.extend(repaired);
            found.sort_by_key(|f| f.cost);
        }
        // from here on only valid timetables matter, if there is one
        if found[0].cost < MANDATORY {
            found.retain(|f| f.cost < MANDATORY);
        }
        let polished = in_threads(threads, |lane| {
            let from = &found[FROM[lane % 6].min(found.len() - 1)];
            let mut searcher = Searcher::new(rules, &plans[from.plan], lane, seed(4, lane), clock, seconds);
            let scale = scale * searcher.measure_scale();
            searcher.resume(&from.lessons);
            searcher.mandatory_weight = MANDATORY_WEIGHT * scale;
            searcher.lane.eject = REPAIR_EJECT[lane % 6];
            let start = if was_valid { POLISH } else { POLISH_AFTER_REPAIR }[lane % 6];
            searcher.anneal(HOT * scale * start, COLD * scale);
            Found { cost: searcher.best, lessons: searcher.best_lessons, plan: from.plan }
        });
        found.extend(polished);
        found.sort_by_key(|f| f.cost);
    }
    found[0].lessons.iter().map(Lesson::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::File;

    const SCHOOL: &str = include_str!("../../tests/data/school.fet");
    const ARCHIVE: &str = include_str!("../../tests/data/school.xml");

    /// After any moves, kept or undone, the cost is the same as counted from the start.
    #[test]
    fn the_cost_stays_right() {
        const MOVES: [Move; 8] = [
            Move::Retime,
            Move::Swap,
            Move::Chain,
            Move::Reshape,
            Move::Reassign,
            Move::RetimeTwice,
            Move::Eject,
            Move::Mend,
        ];
        // another file can be checked too, for its other kinds of rules
        let more = std::env::var("BELLWISE_TEST_FILE").ok().map(|path| std::fs::read_to_string(path).unwrap());
        for text in [Some(SCHOOL), Some(ARCHIVE), more.as_deref()].into_iter().flatten() {
            let problem = File::parse(text).unwrap().problem;
            if problem.times.len() <= 64 { check::<1>(&problem) } else { check::<8>(&problem) }
        }
        fn check<const W: usize>(problem: &Problem) {
            let rules = Rules::<W>::new(problem);
            let plan = Plan::new(problem, false);
            let mut searcher = Searcher::new(&rules, &plan, 0, 7, Clock(Instant::now()), 60.0);
            for i in 0..20_000 {
                searcher.state.begin();
                searcher.try_move(MOVES[i % MOVES.len()]);
                let before = searcher.state.settle();
                if i % 3 == 0 {
                    searcher.state.undo();
                }
                if i % 100 < 2 {
                    let counted = State::<W>::new(&rules, &searcher.state.placed()).cost;
                    assert_eq!(searcher.state.cost, counted, "move {i}, {before} before");
                    searcher.state.check();
                }
            }
        }
    }

    /// Both kinds of repair mend a timetable with every lesson at the first time, and say so to the other threads.
    #[test]
    fn a_broken_timetable_is_repaired() {
        let problem = File::parse(SCHOOL).unwrap().problem;
        let rules = Rules::<1>::new(&problem);
        let plan = Plan::new(&problem, false);
        for lane in [0, ANNEALING_REPAIR[0]] {
            let mut searcher = Searcher::new(&rules, &plan, lane, 1, Clock(Instant::now()), 20.0);
            let mut lessons = searcher.state.placed();
            lessons.iter_mut().for_each(|lesson| lesson.start = 0);
            searcher.resume(&lessons);
            assert!(searcher.best >= MANDATORY);
            searcher.mandatory_weight = MANDATORY_WEIGHT;
            let valid = AtomicUsize::new(0);
            searcher.repair(lane, Finish { valid: &valid, enough: 20.0 });
            assert!(searcher.best < MANDATORY);
            assert_eq!(valid.load(Relaxed), 1, "lane {lane}");
        }
    }
}
