//! FET: the files of Liviu Lalescu's timetabling program.
//!
//! Each activity is one event with one lesson. The resources are the smallest sets of students (subgroups), the
//! teachers and the rooms.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use roxmltree::Node;

use super::{Error, Index, Result, child, children, elements, escape, number, raw, text};
use crate::Timetable;
use crate::problem::{Event, EventRule, Group, GroupRule, Places, Price, Problem, ResourceRule, Role, Shape, TimeList};

const STUDENTS: usize = 0;
const TEACHERS: usize = 1;
const ROOMS: usize = 2;
const ROOM: &str = "room";
/// Begins the name of the roles that are parts of a virtual room.
const REAL: &str = "part of ";
/// A limit that nothing reaches.
const NO_LIMIT: i64 = 999;

/// The rules about teachers and students that the reader knows, without who they are about.
const PEOPLE_RULES: [&str; 41] = [
    "MaxDaysPerWeek",
    "MinDaysPerWeek",
    "MaxGapsPerWeek",
    "MaxGapsPerDay",
    "MaxHoursDaily",
    "MinHoursDaily",
    "EarlyMaxBeginningsAtSecondHour",
    "MaxAfternoonsPerWeek",
    "MaxMorningsPerWeek",
    "MinAfternoonsPerWeek",
    "MinMorningsPerWeek",
    "MaxRealDaysPerWeek",
    "MinRealDaysPerWeek",
    "MaxHoursContinuously",
    "MaxHoursDailyRealDays",
    "MinHoursDailyRealDays",
    "MinHoursPerMorning",
    "MaxGapsPerRealDay",
    "MaxGapsPerWeekForRealDays",
    "MaxZeroGapsPerAfternoon",
    "AfternoonsEarlyMaxBeginningsAtSecondHour",
    "MorningsEarlyMaxBeginningsAtSecondHour",
    "IntervalMaxDaysPerWeek",
    "MaxThreeConsecutiveDays",
    "MaxSpanPerDay",
    "MaxSpanPerRealDay",
    "MinRestingHours",
    "MinRestingHoursBetweenMorningAndAfternoon",
    "MaxBuildingChangesPerDay",
    "MaxBuildingChangesPerRealDay",
    "MaxBuildingChangesPerWeek",
    "MinGapsBetweenBuildingChanges",
    "MaxRoomChangesPerDay",
    "MaxRoomChangesPerRealDay",
    "MaxRoomChangesPerWeek",
    "MinGapsBetweenRoomChanges",
    "ActivityTagMaxHoursDaily",
    "ActivityTagMaxHoursContinuously",
    "ActivityTagMaxHoursDailyRealDays",
    "MaxActivityTagsPerDayFromSet",
    "MaxTwoActivityTagsPerDayFromN1N2N3",
];

/// The days and hours. In the modes of Morocco and Algeria each day of the file is a half-day.
struct Calendar {
    days: Vec<String>,
    hours: Vec<String>,
    /// The names as written, to give back to FET.
    names: Vec<String>,
    half_days: bool,
}

impl Calendar {
    fn read(root: Node) -> Result<Self> {
        let list = |list: &str, item: &str| -> Result<Vec<String>> {
            let node = child(root, list).ok_or_else(|| Error::new(format!("the file has no <{list}>")))?;
            let named: Vec<String> = children(node, item).map(|n| raw(n, "Name").to_owned()).collect();
            if !named.is_empty() {
                return Ok(named);
            }
            // old files have the names directly in the list
            Ok(children(node, "Name").map(|n| n.text().unwrap_or("").to_owned()).collect())
        };
        let (days, hours) = (list("Days_List", "Day")?, list("Hours_List", "Hour")?);
        if days.is_empty() || hours.is_empty() {
            return Err(Error::new("the file has no days or no hours"));
        }
        let names = days.iter().flat_map(|d| hours.iter().map(move |h| format!("{d}\t{h}"))).collect();
        let trimmed = |list: Vec<String>| list.iter().map(|name| name.trim().to_owned()).collect();
        let version = root.attribute("version").unwrap_or("");
        let half_days =
            text(root, "Mode") == "Mornings_Afternoons" || version.contains("algeria") || version.contains("morocco");
        Ok(Self { days: trimmed(days), hours: trimmed(hours), names, half_days })
    }

    fn len(&self) -> usize {
        self.names.len()
    }

    fn time(&self, day: &str, hour: &str) -> Option<usize> {
        let day = self.days.iter().position(|d| d == day)?;
        Some(day * self.hours.len() + self.hours.iter().position(|h| h == hour)?)
    }

    /// The times of a list such as `<Break_Time><Day>…</Day><Hour>…</Hour></Break_Time>`. Newer files have shorter
    /// names for the fields.
    fn times(&self, rule: Node, item: &str, day: &str, hour: &str) -> BTreeSet<usize> {
        children(rule, item).filter_map(|n| self.time(either(n, day, "Day"), either(n, hour, "Hour"))).collect()
    }

    fn day(&self, day: usize) -> std::ops::Range<usize> {
        day * self.hours.len()..(day + 1) * self.hours.len()
    }

    /// The groups of times of each day.
    fn each_day(&self) -> Vec<TimeList> {
        (0..self.days.len()).map(|day| self.day(day).collect()).collect()
    }

    /// The times of each real day.
    fn real_days(&self) -> Vec<TimeList> {
        if self.half_days { self.each_day().chunks(2).map(<[_]>::concat).collect() } else { self.each_day() }
    }

    /// The runs of so many hours in a row.
    fn windows(&self, size: usize) -> Vec<TimeList> {
        let hours = self.hours.len();
        (0..self.len()).filter(|t| t % hours + size <= hours).map(|t| (t..t + size).collect()).collect()
    }

    /// At most so many hours in a row. FET counts an optional rule once for each row that is too long, and the search
    /// repairs a mandatory one better with a count by window.
    fn hours_in_a_row(&self, max: i64, price: Price) -> ResourceRule<TimeList> {
        if price.mandatory {
            ResourceRule::BusyTimes { groups: self.windows(max as usize + 1), min: 0, max }
        } else {
            ResourceRule::LongRows { days: self.each_day(), max }
        }
    }

    /// Times in a real day.
    fn day_length(&self) -> i64 {
        (self.hours.len() * if self.half_days { 2 } else { 1 }) as i64
    }
}

/// At most so many hours on each of these days. An optional rule costs once for each day that is too long.
fn hours_a_day(days: &[TimeList], max: i64, price: Price) -> Vec<(ResourceRule<TimeList>, Price)> {
    let limit = |days: &[TimeList]| ResourceRule::BusyTimes { groups: days.to_vec(), min: 0, max };
    if price.mandatory {
        return vec![(limit(days), price)];
    }
    days.chunks(1).map(|day| (limit(day), Price { shape: Shape::Step, ..price })).collect()
}

/// Stands for the rooms or the buildings of the activities, until these are known.
fn places_later(buildings: bool) -> Arc<Places> {
    Arc::new(Places { of_resource: vec![i32::from(buildings)], ..Places::default() })
}

/// The first of two fields that is there.
fn either<'a>(node: Node<'a, '_>, name: &str, newer: &str) -> &'a str {
    let value = text(node, name);
    if value.is_empty() { text(node, newer) } else { value }
}

fn texts<'a, 'i: 'a>(node: Node<'a, 'i>, tag: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    children(node, tag).map(|n| n.text().map_or("", str::trim))
}

fn is_active(node: &Node) -> bool {
    !matches!(text(*node, "Active"), "false" | "no")
}

fn is_yes(node: Node, tag: &str) -> bool {
    matches!(text(node, tag), "true" | "yes")
}

/// Years, groups and subgroups. The smallest sets are resources.
#[derive(Default)]
struct Students {
    names: Vec<String>,
    position: HashMap<String, usize>,
    /// The resources in each set.
    members: HashMap<String, BTreeSet<usize>>,
    /// How many people are in each set.
    size: HashMap<String, i64>,
}

impl Students {
    fn read(root: Node) -> Self {
        let mut students = Self::default();
        for year in child(root, "Students_List").into_iter().flat_map(|list| children(list, "Year")) {
            students.read_set(year, &["Group", "Subgroup"]);
        }
        students
    }

    fn read_set(&mut self, node: Node, below: &[&str]) -> BTreeSet<usize> {
        let name = text(node, "Name");
        let mut members = BTreeSet::new();
        if let [next, rest @ ..] = below {
            for part in node.children().filter(|c| c.has_tag_name(*next)) {
                members.append(&mut self.read_set(part, rest));
            }
        }
        if members.is_empty() {
            let new = self.names.len();
            let position = *self.position.entry(name.to_owned()).or_insert(new);
            if position == new {
                self.names.push(name.to_owned());
            }
            members.insert(position);
        }
        self.size.insert(name.to_owned(), number(node, "Number_of_Students").unwrap_or(0));
        self.members.entry(name.to_owned()).or_default().extend(&members);
        members
    }

    fn members(&self, set: &str) -> BTreeSet<usize> {
        self.members.get(set).cloned().unwrap_or_default()
    }
}

struct Activity {
    id: String,
    /// The first activity of the split activity that it is part of, or zero.
    group: i64,
    duration: usize,
    teachers: Vec<String>,
    subject: String,
    tags: Vec<String>,
    sets: Vec<String>,
    students: BTreeSet<usize>,
    people: i64,
}

impl Activity {
    fn read(node: Node, students: &Students) -> Result<Self> {
        let list = |tag| texts(node, tag).map(str::to_owned).collect::<Vec<_>>();
        let sets = list("Students");
        let id = text(node, "Id").to_owned();
        Ok(Self {
            group: number(node, "Activity_Group_Id").unwrap_or(0),
            duration: text(node, "Duration")
                .parse()
                .map_err(|_| Error::new(format!("activity {id} has no duration")))?,
            teachers: list("Teacher"),
            subject: text(node, "Subject").to_owned(),
            tags: list("Activity_Tag"),
            students: sets.iter().flat_map(|set| students.members(set)).collect(),
            people: number(node, "Number_of_Students")
                .or_else(|| number(node, "Number_Of_Students"))
                .unwrap_or_else(|| sets.iter().filter_map(|set| students.size.get(set)).sum()),
            sets,
            id,
        })
    }
}

/// The rooms that an activity may have.
#[derive(Clone, Default)]
struct Rooms {
    /// The real rooms for a virtual room, if they are already chosen.
    real: Vec<usize>,
    /// It must be in one of each of these.
    required: Vec<BTreeSet<usize>>,
    preferred: Vec<(BTreeSet<usize>, Price)>,
    /// The rooms of its students or its teacher.
    home: Vec<(BTreeSet<usize>, Price)>,
}

impl Rooms {
    /// Turns the home rooms into rules like the others. FET asks for a home room only when the activity does not get a
    /// room that was asked for it.
    fn settle_home(&mut self) {
        if !self.required.is_empty() {
            return;
        }
        let asked = intersection(self.preferred.iter().map(|(rooms, _)| rooms)).unwrap_or_default();
        for (rooms, price) in std::mem::take(&mut self.home) {
            let enough = &rooms | &asked;
            if price.mandatory {
                self.required.push(enough);
            } else {
                self.preferred.push((enough, price));
            }
        }
    }
}

/// What all sets have in common, or nothing without sets.
fn intersection<'a>(mut sets: impl Iterator<Item = &'a BTreeSet<usize>>) -> Option<BTreeSet<usize>> {
    let first = sets.next()?.clone();
    Some(sets.fold(first, |common, set| &common & set))
}

struct Reader<'a, 'i> {
    calendar: Calendar,
    students: Students,
    teachers: Index,
    rooms: Index,
    /// The first resource that is a teacher and the first that is a room.
    first_teacher: usize,
    first_room: usize,
    activities: Vec<Activity>,
    activity: HashMap<String, usize>,
    rules: Vec<Node<'a, 'i>>,
    unit: i64,
    /// Times when nobody has lessons.
    breaks: BTreeSet<usize>,
    /// Times when each resource cannot be used.
    closed: Vec<BTreeSet<usize>>,
    /// Where each activity may begin.
    starts: Vec<BTreeSet<usize>>,
    activity_rooms: Vec<Rooms>,
    /// The sets of real rooms of each virtual room: it takes one of each.
    virtual_rooms: HashMap<usize, Vec<BTreeSet<usize>>>,
    /// The building of each resource, or minus one.
    buildings: Vec<i32>,
    /// Times when each term is.
    terms: Vec<TimeList>,
    /// The counting resources of each activity.
    tracked: Vec<Vec<usize>>,
    problem: Problem,
}

pub(super) fn read(root: Node) -> Result<Problem> {
    let calendar = Calendar::read(root)?;
    let students = Students::read(root);
    let named = |list: &str, item: &'static str| -> Vec<String> {
        child(root, list).into_iter().flat_map(|l| children(l, item)).map(|n| raw(n, "Name").to_owned()).collect()
    };
    let trimmed = |names: &[String]| names.iter().map(|n| n.trim().to_owned()).collect::<Vec<_>>();
    let (teachers, rooms) = (named("Teachers_List", "Teacher"), named("Rooms_List", "Room"));
    let mut activities = vec![];
    for node in child(root, "Activities_List").into_iter().flat_map(|l| children(l, "Activity")).filter(is_active) {
        activities.push(Activity::read(node, &students)?);
    }
    if activities.is_empty() {
        return Err(Error::new("the file has no activities"));
    }
    let rules: Vec<Node> = ["Time_Constraints_List", "Space_Constraints_List"]
        .iter()
        .filter_map(|list| child(root, list))
        .flat_map(elements)
        .filter(is_active)
        .collect();

    let (first_teacher, first_room) = (students.names.len(), students.names.len() + teachers.len());
    let resources: Vec<String> = [students.names.clone(), teachers.clone(), rooms.clone()].concat();
    let count = resources.len();
    let kinds =
        vec![(0..first_teacher).collect(), (first_teacher..first_room).collect(), (first_room..count).collect()];
    let capacity: Vec<i64> = child(root, "Rooms_List")
        .into_iter()
        .flat_map(|l| children(l, "Room"))
        .map(|room| number(room, "Capacity").unwrap_or(i64::MAX))
        .collect();
    let problem = Problem {
        id: text(root, "Institution_Name").to_owned(),
        times: calendar.names.clone(),
        kinds,
        resource_rules: vec![vec![(ResourceRule::NoClashes, Price::MANDATORY)]; count],
        event_rules: activities.iter().map(one_lesson).collect(),
        resources,
        ..Problem::default()
    };
    let mut buildings = vec![-1; count];
    let mut virtual_rooms = HashMap::new();
    let mut known: Vec<String> = vec![];
    let room_index: HashMap<&str, usize> =
        rooms.iter().enumerate().map(|(r, name)| (name.trim(), first_room + r)).collect();
    for (r, room) in child(root, "Rooms_List").into_iter().flat_map(|l| children(l, "Room")).enumerate() {
        let building = text(room, "Building");
        if !building.is_empty() {
            let at = known.iter().position(|b| b == building).unwrap_or_else(|| {
                known.push(building.to_owned());
                known.len() - 1
            });
            buildings[first_room + r] = at as i32;
        }
        if is_yes(room, "Virtual") {
            let real = |set| texts(set, "Real_Room").filter_map(|name| room_index.get(name).copied()).collect();
            virtual_rooms.insert(first_room + r, children(room, "Set_of_Real_Rooms").map(real).collect());
        }
    }
    let in_term = number(root, "Number_of_Days_Per_Term").unwrap_or(0).max(0) as usize * calendar.hours.len();
    let terms = if in_term == 0 {
        vec![]
    } else {
        (0..calendar.len()).collect::<Vec<_>>().chunks(in_term).map(<[_]>::to_vec).collect()
    };
    let mut reader = Reader {
        virtual_rooms,
        buildings,
        terms,
        teachers: Index::new("teacher", &trimmed(&teachers)),
        rooms: Index::new("room", &trimmed(&rooms)),
        first_teacher,
        first_room,
        activity: activities.iter().enumerate().map(|(e, a)| (a.id.clone(), e)).collect(),
        unit: unit_of(&rules),
        breaks: BTreeSet::new(),
        closed: vec![BTreeSet::new(); count],
        starts: vec![],
        activity_rooms: vec![Rooms::default(); activities.len()],
        tracked: vec![vec![]; activities.len()],
        calendar,
        students,
        activities,
        rules,
        problem,
    };
    reader.read_closed_times();
    reader.limit_starts();
    for rule in reader.rules.clone() {
        reader.add_rule(rule);
    }
    // FET keeps this limit with the teacher, and not as a rule
    if text(root, "Mode") == "Block_Planning" {
        reader.problem.ignored.push("the block planning mode".to_owned());
    }
    if reader.calendar.half_days {
        for (t, node) in child(root, "Teachers_List").into_iter().flat_map(|l| children(l, "Teacher")).enumerate() {
            let behavior = text(node, "Mornings_Afternoons_Behavior");
            let max = match behavior.split(' ').next().unwrap_or("") {
                "" | "Unrestricted" => continue,
                "Exclusive" => 0,
                "One" => 1,
                "Two" => 2,
                "Three" => 3,
                "Four" => 4,
                "Five" => 5,
                _ => {
                    reader.problem.ignored.push(format!("mornings and afternoons: {behavior}"));
                    continue;
                }
            };
            let days = reader.calendar.each_day().chunks(2).map(|two| (two[0].clone(), two[1].clone())).collect();
            let rule = ResourceRule::BothHalves { days, max };
            reader.problem.resource_rules[first_teacher + t].push((rule, Price::MANDATORY));
        }
    }
    reader.merge_students();
    reader.add_events(&capacity);
    reader.settle_places();
    let Reader { mut problem, unit, .. } = reader;
    problem.optional_unit = unit as f64 / 10_000.0;
    problem.ignored.sort();
    problem.ignored.dedup();
    Ok(problem)
}

/// An activity is one lesson, and it needs a time. Leaving it out is worse than any single clash.
fn one_lesson(activity: &Activity) -> Vec<(EventRule<TimeList>, Price)> {
    let duration = activity.duration as i64;
    vec![
        (EventRule::NeedsTime, Price { weight: 3, ..Price::MANDATORY }),
        (EventRule::Lessons { shortest: duration, longest: duration, min: 1, max: 1 }, Price::MANDATORY),
    ]
}

fn weight(rule: Node) -> f64 {
    text(rule, "Weight_Percentage").parse().unwrap_or(100.0)
}

/// The weight in hundredths of a point.
fn hundredths(weight: f64) -> i64 {
    (weight * 100.0).round() as i64
}

/// The largest number that divides all optional weights: with it they become small whole numbers.
fn unit_of(rules: &[Node]) -> i64 {
    fn divisor(a: i64, b: i64) -> i64 {
        if b == 0 { a } else { divisor(b, a % b) }
    }
    let optional = rules.iter().map(|rule| weight(*rule)).filter(|w| *w > 0.0 && *w < 100.0);
    optional.fold(0, |unit, weight| divisor(hundredths(weight), unit)).max(1)
}

impl Reader<'_, '_> {
    /// What it costs to break a rule. Nothing, if its weight is zero.
    fn price(&self, rule: Node) -> Option<Price> {
        let weight = weight(rule);
        if weight >= 100.0 {
            Some(Price::MANDATORY)
        } else if weight > 0.0 {
            Some(Price { mandatory: false, weight: hundredths(weight) / self.unit, shape: Shape::Linear })
        } else {
            None
        }
    }

    fn teacher(&self, rule: Node) -> Option<usize> {
        self.teachers.find(either(rule, "Teacher_Name", "Teacher")).map(|t| self.first_teacher + t)
    }

    fn read_closed_times(&mut self) {
        for rule in self.rules.clone() {
            let not_available = || self.calendar.times(rule, "Not_Available_Time", "Day", "Hour");
            let (resources, times) = match rule.tag_name().name() {
                "ConstraintBreakTimes" => {
                    self.breaks.extend(self.calendar.times(rule, "Break_Time", "Day", "Hour"));
                    continue;
                }
                "ConstraintTeacherNotAvailableTimes" => (self.teacher(rule).into_iter().collect(), not_available()),
                "ConstraintRoomNotAvailableTimes" => {
                    let room = self.rooms.find(text(rule, "Room")).map(|r| self.first_room + r);
                    if weight(rule) < 100.0 {
                        let times = not_available().into_iter().collect();
                        if let (Some(room), Some(price)) = (room, self.price(rule)) {
                            self.problem.resource_rules[room].push((ResourceRule::Unavailable(times), price));
                        }
                        continue;
                    }
                    (room.into_iter().collect(), not_available())
                }
                "ConstraintStudentsSetNotAvailableTimes" => {
                    (self.students.members(text(rule, "Students")), not_available())
                }
                _ => continue,
            };
            for resource in resources {
                self.closed[resource].extend(&times);
            }
        }
        // for students and teachers these times are taken from the starts of their activities
        for room in self.first_room..self.closed.len() {
            if !self.closed[room].is_empty() {
                let times = self.closed[room].iter().copied().collect();
                self.problem.resource_rules[room].push((ResourceRule::Unavailable(times), Price::MANDATORY));
            }
        }
    }

    /// Activities stay inside a day, outside breaks and in the hours of their teachers and students.
    fn limit_starts(&mut self) {
        let hours = self.calendar.hours.len();
        for activity in &self.activities {
            let teachers = activity.teachers.iter().filter_map(|name| self.teachers.find(name));
            let people: Vec<usize> =
                activity.students.iter().copied().chain(teachers.map(|t| self.first_teacher + t)).collect();
            let free = |time: usize| {
                !self.breaks.contains(&time) && people.iter().all(|&who| !self.closed[who].contains(&time))
            };
            let fits = |&start: &usize| {
                start % hours + activity.duration <= hours && (start..start + activity.duration).all(free)
            };
            self.starts.push((0..self.calendar.len()).filter(fits).collect());
        }
    }

    /// The open times of each day of a resource.
    fn open_days(&self, resource: usize) -> Vec<TimeList> {
        let open = |time: &usize| !self.closed[resource].contains(time) && !self.breaks.contains(time);
        (0..self.calendar.days.len()).map(|day| self.calendar.day(day).filter(open).collect()).collect()
    }

    /// The teachers or students that a rule is about.
    fn people(&self, kind: &str, rule: Node) -> Vec<usize> {
        if kind.starts_with("Teachers") {
            (self.first_teacher..self.first_room).collect()
        } else if kind.starts_with("Teacher") {
            self.teacher(rule).into_iter().collect()
        } else if kind.starts_with("StudentsSet") {
            self.students.members(text(rule, "Students")).into_iter().collect()
        } else {
            (0..self.first_teacher).collect()
        }
    }

    /// The activities that a rule about times is about: one, or all that match its filter.
    fn activities(&self, kind: &str, rule: Node) -> Vec<usize> {
        if kind.starts_with("Activity") {
            return self.activity.get(text(rule, "Activity_Id")).copied().into_iter().collect();
        }
        let teacher = either(rule, "Teacher_Name", "Teacher");
        let students = either(rule, "Students_Name", "Students");
        let subject = either(rule, "Subject_Name", "Subject");
        let tag = either(rule, "Activity_Tag_Name", "Activity_Tag");
        let duration = number(rule, "Duration").unwrap_or(0) as usize;
        let members = self.students.members(students);
        let component = number(rule, "Component_Number").unwrap_or(0);
        let is_component = |a: &Activity| match (a.group, a.id.parse::<i64>()) {
            (0, _) | (_, Err(_)) => component == 1,
            (group, Ok(id)) => component == id - group + 1,
        };
        let matches = |a: &Activity| {
            (teacher.is_empty() || a.teachers.iter().any(|t| t == teacher))
                && (students.is_empty() || !members.is_disjoint(&a.students))
                && (subject.is_empty() || a.subject == subject)
                && (tag.is_empty() || a.tags.iter().any(|t| t == tag))
                && (duration == 0 || a.duration == duration)
                && (!kind.starts_with("Subactivities") || is_component(a))
        };
        (0..self.activities.len()).filter(|&e| matches(&self.activities[e])).collect()
    }

    fn listed_activities(&self, rule: Node) -> Vec<usize> {
        texts(rule, "Activity_Id").filter_map(|id| self.activity.get(id).copied()).collect()
    }

    fn add_rule(&mut self, rule: Node) {
        let kind = rule.tag_name().name().trim_start_matches("Constraint");
        if kind == "MinDaysBetweenActivities" {
            self.add_days_between(rule);
            return;
        }
        let Some(price) = self.price(rule) else { return };
        let known = match kind {
            "BasicCompulsoryTime"
            | "BasicCompulsorySpace"
            | "BreakTimes"
            | "TeacherNotAvailableTimes"
            | "StudentsSetNotAvailableTimes"
            | "RoomNotAvailableTimes" => true,
            "ActivitiesSameStartingTime" => {
                let events = self.listed_activities(rule);
                if let [first, rest @ ..] = events.as_slice()
                    && !rest.is_empty()
                {
                    let duration = |e: &usize| self.activities[*e].duration;
                    let equal = rest.iter().all(|e| duration(e) == duration(first));
                    let rule = if equal && price.mandatory { GroupRule::Together } else { GroupRule::SameStart };
                    self.problem.groups.push(Group { events, rule, price });
                }
                true
            }
            "ActivityEndsStudentsDay" | "ActivitiesEndStudentsDay" => {
                let price = Price { shape: Shape::Step, ..price };
                for event in self.activities(kind, rule) {
                    for &students in &self.activities[event].students {
                        let rule = ResourceRule::LastOfDay { event, day_length: self.calendar.hours.len() };
                        self.problem.resource_rules[students].push((rule, price));
                    }
                }
                true
            }
            _ => {
                self.add_set_rule(kind, rule, price)
                    || self.add_preferred_times(kind, rule, price)
                    || self.add_people_rule(kind, rule, price)
                    || self.add_rooms(kind, rule, price)
            }
        };
        if !known {
            self.problem.ignored.push(kind.to_owned());
        }
    }

    /// Activities on different days. Parts of this rule are mandatory in FET whatever its weight is.
    fn add_days_between(&mut self, rule: Node) {
        let events = self.listed_activities(rule);
        if events.len() < 2 {
            return;
        }
        let day_length = self.calendar.day_length();
        let price = self.price(rule);
        if let Some(price) = price {
            let rule = GroupRule::DaysApart { day_length, min: number(rule, "MinDays").unwrap_or(1) };
            self.problem.groups.push(Group { events: events.clone(), rule, price });
        }
        let same_day = if is_yes(rule, "Consecutive_If_Same_Day") {
            GroupRule::Adjacent { day_length, half_length: self.calendar.hours.len() as i64 }
        } else if events.len() > 2 && price.is_none_or(|p| !p.mandatory) {
            GroupRule::TwoADay { day_length }
        } else {
            return;
        };
        self.problem.groups.push(Group { events, rule: same_day, price: Price::MANDATORY });
    }

    /// A resource that only counts when these activities are.
    fn track(&mut self, name: &str, events: &[usize], rule: ResourceRule<TimeList>, price: Price) {
        // the subgroups of a class often have the same activities: one is enough
        for resource in self.first_room + self.rooms.0.len()..self.problem.resources.len() {
            let (known, known_price) = &mut self.problem.resource_rules[resource][0];
            if *known == rule
                && (known_price.mandatory, known_price.shape) == (price.mandatory, price.shape)
                && events.iter().all(|&e| self.tracked[e].contains(&resource))
                && self.tracked.iter().filter(|tracked| tracked.contains(&resource)).count() == events.len()
            {
                if !price.mandatory {
                    known_price.weight += price.weight;
                }
                return;
            }
        }
        let resource = self.problem.resources.len();
        self.problem.resources.push(name.to_owned());
        self.problem.resource_rules.push(vec![(rule, price)]);
        for &event in events {
            self.tracked[event].push(resource);
        }
    }

    /// Rules about sets of activities, and those about teachers that the other methods do not know.
    fn add_set_rule(&mut self, kind: &str, rule: Node, price: Price) -> bool {
        let field = |tag| number(rule, tag).unwrap_or(0);
        let events = self.listed_activities(rule);
        let single = events.iter().all(|&e| self.activities[e].duration == 1);
        let (all, hours) = (self.calendar.len(), self.calendar.hours.len());
        let days = self.calendar.each_day();
        let windows = |size: usize| -> Vec<TimeList> {
            (0..all).filter(|t| t % hours + size <= hours).map(|t| (t..t + size).collect()).collect()
        };
        let slots = || self.calendar.times(rule, "Selected_Time_Slot", "Selected_Day", "Selected_Hour");
        match kind {
            "ActivitiesMinSimultaneousInSelectedTimeSlots" => {
                let least = field("Min_Number_of_Simultaneous_Activities");
                let least = if is_yes(rule, "Allow_Empty_Slots") { -least } else { least };
                let counts = slots().into_iter().map(|t| (vec![t], least, NO_LIMIT)).collect();
                let rule = if single { GroupRule::Spread(counts) } else { GroupRule::Parallel(counts) };
                self.problem.groups.push(Group { events, rule, price });
            }
            "ActivitiesMaxSimultaneousInSelectedTimeSlots" => {
                let most = field("Max_Number_of_Simultaneous_Activities");
                let counts = slots().into_iter().map(|t| (vec![t], 0, most)).collect();
                let rule = if single { GroupRule::Spread(counts) } else { GroupRule::Parallel(counts) };
                self.problem.groups.push(Group { events, rule, price });
            }
            // the count of FET is by pairs, but as counts by window the search repairs it better
            "MinGapsBetweenActivities" if single && price.mandatory => {
                let size = field("MinGaps") as usize + 1;
                let rule = GroupRule::Spread(windows(size).into_iter().map(|w| (w, 0, 1)).collect());
                self.problem.groups.push(Group { events, rule, price });
            }
            "MinGapsBetweenActivities" => {
                let rule = GroupRule::GapsBetween { day_length: hours as i64, min: field("MinGaps") };
                self.problem.groups.push(Group { events, rule, price });
            }
            "MaxDaysBetweenActivities" => {
                let rule = GroupRule::DaysNear { day_length: self.calendar.day_length(), max: field("MaxDays") };
                self.problem.groups.push(Group { events, rule, price });
            }
            "ActivitiesSameStartingDay" | "ActivitiesSameStartingHour" => {
                let rule = GroupRule::SameStarting { day_length: hours as i64, hour: kind.ends_with("Hour") };
                self.problem.groups.push(Group { events, rule, price });
            }
            "TwoActivitiesGrouped" | "ThreeActivitiesGrouped" | "TwoActivitiesOrderedIfSameDay" => {
                let named = ["First_Activity_Id", "Second_Activity_Id", "Third_Activity_Id"]
                    .iter()
                    .filter(|tag| child(rule, tag).is_some());
                let events: Vec<usize> =
                    named.clone().filter_map(|tag| self.activity.get(text(rule, tag)).copied()).collect();
                // with an activity that is not active FET leaves the rule out
                if events.len() < 2 || events.len() != named.count() {
                    return true;
                }
                let day_length = hours as i64;
                let rule = if kind.ends_with("Grouped") {
                    GroupRule::InARow { day_length, breaks: self.breaks.iter().copied().collect(), ordered: false }
                } else {
                    GroupRule::OrderInDay { day_length }
                };
                self.problem.groups.push(Group { events, rule, price });
            }
            "ActivitiesMaxTotalNumberOfStudentsInSelectedTimeSlots" => {
                let people = events.iter().map(|&e| self.activities[e].people).collect();
                let times = slots().into_iter().map(|t| vec![t]).collect();
                let rule = GroupRule::People(times, field("Max_Total_Number_of_Students"), people);
                self.problem.groups.push(Group { events, rule, price });
            }
            "ActivitiesOccupyMinTimeSlotsFromSelection" => {
                let min = field("Min_Number_of_Occupied_Time_Slots");
                let groups = slots().into_iter().map(|t| vec![t]).collect();
                self.track("occupied times", &events, ResourceRule::BusyGroups { groups, min, max: NO_LIMIT }, price);
            }
            "ActivitiesMaxInATerm" if !self.terms.is_empty() => {
                let max = field("Max_Number_of_Activities_in_A_Term");
                let rule = GroupRule::Spread(self.terms.iter().map(|term| (term.clone(), 0, max)).collect());
                self.problem.groups.push(Group { events, rule, price });
            }
            "ActivitiesOccupyMaxTerms" if !self.terms.is_empty() => {
                let max = field("Max_Number_of_Occupied_Terms");
                let groups = self.terms.clone();
                self.track("terms", &events, ResourceRule::BusyGroups { groups, min: 0, max }, price);
            }
            "ActivitiesOccupyMaxDifferentRooms" => {
                let rule =
                    GroupRule::FewPlaces { max: field("Max_Number_of_Different_Rooms"), places: places_later(false) };
                self.problem.groups.push(Group { events, rule, price: Price { shape: Shape::Step, ..price } });
            }
            "ActivitiesSameRoomIfConsecutive" => {
                let rule = GroupRule::SamePlaceInARow { day_length: hours as i64, places: places_later(false) };
                self.problem.groups.push(Group { events, rule, price });
            }
            "RoomMaxActivityTagsPerDayFromSet" | "RoomsMaxActivityTagsPerDayFromSet" => {
                let rooms: Vec<usize> = if kind.starts_with("Rooms") {
                    (self.first_room..self.first_room + self.rooms.0.len()).collect()
                } else {
                    self.rooms.find(text(rule, "Room")).map(|r| self.first_room + r).into_iter().collect()
                };
                let kinds = self.kinds(rule);
                for room in rooms {
                    let max = field("Maximum_Allowed_Activity_Tags");
                    let rule = ResourceRule::Kinds { days: days.clone(), max, of_event: kinds.clone() };
                    self.problem.resource_rules[room].push((rule, price));
                }
            }
            "ActivitiesNotOverlapping" => self.track("not overlapping", &events, ResourceRule::NoClashes, price),
            "TwoActivitiesConsecutive" | "TwoActivitiesOrdered" => {
                let find = |tag| self.activity.get(text(rule, tag)).copied();
                if let (Some(a), Some(b)) = (find("First_Activity_Id"), find("Second_Activity_Id")) {
                    // FET counts whether the order is wrong, not by how much; the distance guides the search
                    let shape = if price.mandatory { price.shape } else { Shape::Step };
                    let price = Price { shape, ..price };
                    let rule = if kind == "TwoActivitiesConsecutive" {
                        let breaks = self.breaks.iter().copied().collect();
                        GroupRule::InARow { day_length: hours as i64, breaks, ordered: true }
                    } else {
                        GroupRule::Order { min: 0, max: NO_LIMIT }
                    };
                    self.problem.groups.push(Group { events: vec![a, b], rule, price });
                }
            }
            "ActivitiesOccupyMaxTimeSlotsFromSelection" => {
                let max = field("Max_Number_of_Occupied_Time_Slots");
                let groups = vec![slots().into_iter().collect()];
                self.track("occupied times", &events, ResourceRule::BusyTimes { groups, min: 0, max }, price);
            }
            "TeacherIntervalMaxDaysPerWeek" => {
                let Some(who) = self.teacher(rule) else { return true };
                let at = |tag| self.calendar.hours.iter().position(|h| h == text(rule, tag));
                let (from, to) = (at("Interval_Start_Hour").unwrap_or(0), at("Interval_End_Hour").unwrap_or(hours));
                let groups = (0..days.len()).map(|d| (d * hours + from..d * hours + to).collect()).collect();
                let max = field("Max_Days_Per_Week");
                self.problem.resource_rules[who].push((ResourceRule::BusyGroups { groups, min: 0, max }, price));
            }
            "TeacherPairOfMutuallyExclusiveTimeSlots" => {
                let Some(who) = self.teacher(rule) else { return true };
                let slot = |tag| {
                    child(rule, tag).and_then(|n| {
                        self.calendar.time(either(n, "Preferred_Day", "Day"), either(n, "Preferred_Hour", "Hour"))
                    })
                };
                let (Some(a), Some(b)) = (slot("First_Time_Slot"), slot("Second_Time_Slot")) else { return false };
                let groups = vec![vec![a], vec![b]];
                self.problem.resource_rules[who].push((ResourceRule::BusyGroups { groups, min: 0, max: 1 }, price));
            }
            "StudentsSetActivityTagMinHoursDaily" => {
                let members = self.students.members(text(rule, "Students"));
                let tag = text(rule, "Activity_Tag");
                for who in members {
                    let of = |a: &Activity| a.students.contains(&who) && a.tags.iter().any(|t| t == tag);
                    let events: Vec<usize> = (0..self.activities.len()).filter(|&e| of(&self.activities[e])).collect();
                    let min = field("Minimum_Hours_Daily");
                    let rule = ResourceRule::BusyTimes { groups: days.clone(), min, max: NO_LIMIT };
                    self.track("tag hours a day", &events, rule, price);
                }
            }
            _ => return false,
        }
        true
    }

    fn add_preferred_times(&mut self, kind: &str, rule: Node, price: Price) -> bool {
        let slots = matches!(
            kind,
            "ActivityPreferredTimeSlots" | "ActivitiesPreferredTimeSlots" | "SubactivitiesPreferredTimeSlots"
        );
        let times = match kind {
            "ActivityPreferredStartingTime" => {
                // an empty field means any
                let day = either(rule, "Preferred_Day", "Day");
                let hour = either(rule, "Preferred_Hour", "Hour");
                let hours = self.calendar.hours.len();
                let fits = |t: &usize| {
                    (day.is_empty() || self.calendar.days[t / hours] == day)
                        && (hour.is_empty() || self.calendar.hours[t % hours] == hour)
                };
                (0..self.calendar.len()).filter(fits).collect()
            }
            "ActivityPreferredStartingTimes"
            | "ActivitiesPreferredStartingTimes"
            | "SubactivitiesPreferredStartingTimes" => self.calendar.times(
                rule,
                "Preferred_Starting_Time",
                "Preferred_Starting_Day",
                "Preferred_Starting_Hour",
            ),
            _ if slots => self.calendar.times(rule, "Preferred_Time_Slot", "Preferred_Day", "Preferred_Hour"),
            _ => return false,
        };
        for event in self.activities(kind, rule) {
            if price.mandatory {
                let length = if slots { self.activities[event].duration } else { 1 };
                self.starts[event].retain(|&start| (start..start + length).all(|time| times.contains(&time)));
            } else {
                let times = times.iter().copied().collect();
                let rule = if slots { EventRule::Inside(times) } else { EventRule::Starts(times) };
                self.problem.event_rules[event].push((rule, price));
            }
        }
        true
    }

    /// Which of the tags of a rule each activity has, one bit for each.
    fn kinds(&self, rule: Node) -> Arc<Vec<u64>> {
        let mut tags: Vec<&str> = texts(rule, "Activity_Tag").collect();
        if tags.is_empty() {
            tags = vec!["N1", "N2", "N3"];
        }
        let of = |a: &Activity| {
            let has = |tag: &&str| a.tags.iter().any(|t| t == tag);
            tags.iter()
                .enumerate()
                .filter(|(_, tag)| has(tag))
                .map(|(i, _)| 1 << (i % 64))
                .fold(0, |all, bit| all | bit)
        };
        Arc::new(self.activities.iter().map(of).collect())
    }

    /// Where each activity is, now that the rooms of the activities are known.
    fn settle_places(&mut self) {
        let count = self.problem.resources.len();
        let role = |e: usize| self.problem.events[e].roles.iter().position(|role| role.kind == ROOMS);
        let events = 0..self.problem.events.len();
        let role: Vec<Option<usize>> = events.clone().map(role).collect();
        let whole = events.map(|e| {
            let name = &self.problem.events[e].roles[role[e]?].name;
            let name = name.strip_prefix(REAL)?;
            (self.first_room..self.first_room + self.rooms.0.len()).find(|&r| self.problem.resources[r] == name)
        });
        let whole: Vec<Option<usize>> = whole.collect();
        let place = |of_resource: Vec<i32>| {
            let fixed = whole.iter().map(|room| room.map(|room| of_resource[room])).collect();
            Arc::new(Places { of_resource, role: role.clone(), fixed })
        };
        let rooms = place((0..count as i32).collect());
        let mut buildings = self.buildings.clone();
        buildings.resize(count, -1);
        let buildings = place(buildings);
        let settle = |places: &mut Arc<Places>| {
            *places = if places.of_resource == [1] { buildings.clone() } else { rooms.clone() };
        };
        for (rule, _) in self.problem.resource_rules.iter_mut().flatten() {
            if let ResourceRule::Moves { places, .. } | ResourceRule::MoveGaps { places, .. } = rule {
                settle(places);
            }
        }
        for group in &mut self.problem.groups {
            if let GroupRule::FewPlaces { places, .. } | GroupRule::SamePlaceInARow { places, .. } = &mut group.rule {
                settle(places);
            }
        }
    }

    fn add_people_rule(&mut self, kind: &str, rule: Node, price: Price) -> bool {
        let prefix = ["Teachers", "Teacher", "StudentsSet", "Students"].iter().find(|who| kind.starts_with(**who));
        let Some(name) = prefix.map(|who| &kind[who.len()..]).filter(|name| PEOPLE_RULES.contains(name)) else {
            return false;
        };
        let field = |tag| number(rule, tag).unwrap_or(0);
        let days = self.calendar.each_day();
        let halves =
            |odd: usize| days.iter().enumerate().filter(move |(d, _)| d % 2 == odd).map(|(_, day)| day.clone());
        let half_day = ["Morning", "Afternoon", "RealDay", "ThreeConsecutive"].iter().any(|part| name.contains(part));
        if half_day && !self.calendar.half_days {
            return false;
        }
        let hours = self.calendar.hours.len();
        let spare = i64::from(is_yes(rule, "Allow_One_Day_Exception_of_Plus_One"));
        let step = Price { shape: if price.mandatory { price.shape } else { Shape::Step }, ..price };
        for who in self.people(kind, rule) {
            let open = self.open_days(who);
            let mut rules = vec![];
            match name {
                "MaxDaysPerWeek" => {
                    let max = field("Max_Days_Per_Week");
                    rules.push((ResourceRule::BusyGroups { groups: days.clone(), min: 0, max }, price));
                }
                "MinDaysPerWeek" => {
                    let min = field("Minimum_Days_Per_Week");
                    rules.push((ResourceRule::BusyGroups { groups: days.clone(), min, max: NO_LIMIT }, price));
                }
                "MaxGapsPerWeek" => rules.push((ResourceRule::Gaps { days: open, max: field("Max_Gaps") }, price)),
                "MaxAfternoonsPerWeek" | "MaxMorningsPerWeek" => {
                    let is_afternoon = name.contains("Afternoon");
                    let max = field(if is_afternoon { "Max_Afternoons_Per_Week" } else { "Max_Mornings_Per_Week" });
                    let groups = halves(usize::from(is_afternoon)).collect();
                    rules.push((ResourceRule::BusyGroups { groups, min: 0, max }, price));
                }
                "MinAfternoonsPerWeek" | "MinMorningsPerWeek" => {
                    let is_afternoon = name.contains("Afternoon");
                    let min = {
                        // the rules of teachers and of students name the same field differently
                        let names = if is_afternoon {
                            ["Minimum_Afternoons_Per_Week", "Min_Afternoons_Per_Week"]
                        } else {
                            ["Minimum_Mornings_Per_Week", "Min_Mornings_Per_Week"]
                        };
                        names.into_iter().map(field).max().unwrap_or(0)
                    };
                    let groups = halves(usize::from(is_afternoon)).collect();
                    rules.push((ResourceRule::BusyGroups { groups, min, max: NO_LIMIT }, price));
                }
                "MaxRealDaysPerWeek" => {
                    let (groups, max) = (self.calendar.real_days(), field("Max_Days_Per_Week"));
                    rules.push((ResourceRule::BusyGroups { groups, min: 0, max }, price));
                }
                "MinRealDaysPerWeek" => {
                    let (groups, min) = (self.calendar.real_days(), field("Minimum_Days_Per_Week"));
                    rules.push((ResourceRule::BusyGroups { groups, min, max: NO_LIMIT }, price));
                }
                "MaxHoursContinuously" => {
                    rules.push((self.calendar.hours_in_a_row(field("Maximum_Hours_Continuously"), price), price));
                }
                "MaxHoursDailyRealDays" | "MinHoursDailyRealDays" => {
                    let (min, max) = if name.starts_with("Max") {
                        (0, field("Maximum_Hours_Daily"))
                    } else {
                        (field("Minimum_Hours_Daily"), NO_LIMIT)
                    };
                    let real = self.calendar.real_days();
                    let limit = |day: &TimeList| ResourceRule::BusyTimes { groups: vec![day.clone()], min, max };
                    rules.extend(real.iter().map(|day| (limit(day), step)));
                    if min > 0 && text(rule, "Allow_Empty_Days") == "false" {
                        let all = real.len() as i64;
                        rules.push((ResourceRule::BusyGroups { groups: real, min: all, max: all }, price));
                    }
                }
                "MinHoursPerMorning" => {
                    let groups: Vec<TimeList> = halves(0).collect();
                    let min = field("Minimum_Hours_Per_Morning");
                    rules.push((ResourceRule::BusyTimes { groups: groups.clone(), min, max: NO_LIMIT }, price));
                    if !is_yes(rule, "Allow_Empty_Mornings") {
                        let all = groups.len() as i64;
                        rules.push((ResourceRule::BusyGroups { groups, min: all, max: all }, price));
                    }
                }
                "MaxGapsPerRealDay" => {
                    let days = open.chunks(2).map(<[_]>::concat).collect();
                    rules.push((ResourceRule::DailyGaps { days, max: field("Max_Gaps"), spare }, price));
                }
                "MaxGapsPerWeekForRealDays" => {
                    let days = open.chunks(2).map(<[_]>::concat).collect();
                    rules.push((ResourceRule::Gaps { days, max: field("Max_Gaps") }, price));
                }
                "MaxZeroGapsPerAfternoon" => {
                    let days = open.into_iter().skip(1).step_by(2).collect();
                    rules.push((ResourceRule::Gaps { days, max: 0 }, price));
                }
                "AfternoonsEarlyMaxBeginningsAtSecondHour" | "MorningsEarlyMaxBeginningsAtSecondHour" => {
                    let days = open.into_iter().skip(usize::from(name.starts_with('A'))).step_by(2).collect();
                    rules.push((ResourceRule::LateStarts { days, max: field("Max_Beginnings_At_Second_Hour") }, price));
                }
                "IntervalMaxDaysPerWeek" => {
                    let at = |tag| self.calendar.hours.iter().position(|h| h == text(rule, tag));
                    let (from, to) = (at("Interval_Start_Hour").unwrap_or(0), at("Interval_End_Hour").unwrap_or(hours));
                    let groups = days.iter().map(|day| day[from..to].to_vec()).collect();
                    let max = field("Max_Days_Per_Week");
                    rules.push((ResourceRule::BusyGroups { groups, min: 0, max }, price));
                }
                "MaxThreeConsecutiveDays" => {
                    let exception = is_yes(rule, "Allow_Afternoon_Morning_Afternoon_Morning_Exception");
                    for (_, four) in days.windows(4).enumerate().filter(|(d, _)| d % 2 == 0 || !exception) {
                        rules.push((ResourceRule::BusyGroups { groups: four.to_vec(), min: 0, max: 3 }, price));
                    }
                }
                "MaxSpanPerDay" | "MaxSpanPerRealDay" => {
                    let days = if name.ends_with("RealDay") { self.calendar.real_days() } else { days.clone() };
                    rules.push((ResourceRule::Span { days, max: field("Max_Span"), spare }, price));
                }
                "MinRestingHours" | "MinRestingHoursBetweenMorningAndAfternoon" => {
                    let min = field("Minimum_Resting_Hours");
                    let mut nights: Vec<_> = days.windows(2).map(|two| (two[0].clone(), two[1].clone())).collect();
                    if name != "MinRestingHours" {
                        nights = nights.into_iter().step_by(2).collect();
                    } else if is_yes(rule, "Circular") {
                        nights.push((days[days.len() - 1].clone(), days[0].clone()));
                    }
                    rules.push((ResourceRule::Rest { nights, min }, price));
                }
                _ if name.contains("BuildingChanges") || name.contains("RoomChanges") => {
                    let is_building = name.contains("Building");
                    let what = if is_building { "Building" } else { "Room" };
                    let places = places_later(is_building);
                    if name.starts_with("MinGaps") {
                        let min = number(rule, &format!("Min_Gaps_Between_{what}_Changes")).unwrap_or(0);
                        rules.push((ResourceRule::MoveGaps { days: days.clone(), min, places }, price));
                    } else if name.ends_with("Week") {
                        let max = number(rule, &format!("Max_{what}_Changes_Per_Week")).unwrap_or(0);
                        rules.push((ResourceRule::Moves { days: days.clone(), max, places }, price));
                    } else {
                        let real = name.ends_with("RealDay");
                        let max = number(rule, &format!("Max_{what}_Changes_Per_Day")).unwrap_or(0);
                        for day in if real { self.calendar.real_days() } else { days.clone() } {
                            let rule = ResourceRule::Moves { days: vec![day], max, places: places.clone() };
                            rules.push((rule, price));
                        }
                    }
                }
                "ActivityTagMaxHoursDaily" | "ActivityTagMaxHoursContinuously" | "ActivityTagMaxHoursDailyRealDays" => {
                    let tag = either(rule, "Activity_Tag_Name", "Activity_Tag");
                    let max = field(if name.ends_with("Continuously") {
                        "Maximum_Hours_Continuously"
                    } else {
                        "Maximum_Hours_Daily"
                    });
                    let real = self.calendar.real_days();
                    let limits = match name {
                        "ActivityTagMaxHoursDaily" => hours_a_day(&days, max, price),
                        "ActivityTagMaxHoursDailyRealDays" => hours_a_day(&real, max, price),
                        _ => vec![(self.calendar.hours_in_a_row(max, price), price)],
                    };
                    let is_there = |a: &Activity| {
                        a.students.contains(&who)
                            || a.teachers
                                .iter()
                                .any(|t| self.teachers.find(t).is_some_and(|t| self.first_teacher + t == who))
                    };
                    let of = |a: &Activity| a.tags.iter().any(|t| t == tag) && is_there(a);
                    let events: Vec<usize> = (0..self.activities.len()).filter(|&e| of(&self.activities[e])).collect();
                    if events.iter().map(|&e| self.activities[e].duration as i64).sum::<i64>() > max {
                        for (limit, price) in limits {
                            self.track("tag hours", &events, limit, price);
                        }
                    }
                    continue;
                }
                "MaxActivityTagsPerDayFromSet" | "MaxTwoActivityTagsPerDayFromN1N2N3" => {
                    let max = if name.ends_with("N3") { 2 } else { field("Maximum_Allowed_Activity_Tags") };
                    rules.push((ResourceRule::Kinds { days: days.clone(), max, of_event: self.kinds(rule) }, price));
                }
                "MaxGapsPerDay" if spare > 0 => {
                    rules.push((ResourceRule::DailyGaps { days: open, max: field("Max_Gaps"), spare }, price));
                }
                "MaxGapsPerDay" => {
                    let gaps = |day| (ResourceRule::Gaps { days: vec![day], max: field("Max_Gaps") }, price);
                    rules.extend(open.into_iter().map(gaps));
                }
                "MaxHoursDaily" => {
                    // an optional rule costs once for each day that is too long
                    let shape = if price.mandatory { price.shape } else { Shape::Step };
                    let max = field("Maximum_Hours_Daily");
                    let limit = |day: &TimeList| ResourceRule::BusyTimes { groups: vec![day.clone()], min: 0, max };
                    rules.extend(days.iter().map(|day| (limit(day), Price { shape, ..price })));
                }
                "MinHoursDaily" => {
                    let min = field("Minimum_Hours_Daily");
                    rules.push((ResourceRule::BusyTimes { groups: days.clone(), min, max: NO_LIMIT }, price));
                    if !(is_yes(rule, "Allow_Empty_Days") || text(rule, "Allow_Empty_Days").is_empty()) {
                        // with half-days FET asks for some lesson on each real day
                        let real = self.calendar.real_days();
                        let all = real.len() as i64;
                        let weight = if self.calendar.half_days { price.weight } else { price.weight * min };
                        let every_day = ResourceRule::BusyGroups { groups: real, min: all, max: all };
                        rules.push((every_day, Price { weight, ..price }));
                    }
                }
                _ => {
                    let max = field("Max_Beginnings_At_Second_Hour");
                    rules.push((ResourceRule::LateStarts { days: open, max }, price));
                }
            }
            self.problem.resource_rules[who].append(&mut rules);
        }
        true
    }

    fn add_rooms(&mut self, kind: &str, rule: Node, price: Price) -> bool {
        let Some(about) = ["PreferredRooms", "PreferredRoom", "HomeRooms", "HomeRoom"]
            .iter()
            .find_map(|suffix| kind.strip_suffix(suffix))
        else {
            return false;
        };
        let applies: Box<dyn Fn(&Activity) -> bool> = match about {
            "Activity" => Box::new(|a| a.id == text(rule, "Activity_Id")),
            "Subject" => Box::new(|a| a.subject == text(rule, "Subject")),
            "ActivityTag" => Box::new(|a| a.tags.iter().any(|t| t == text(rule, "Activity_Tag"))),
            "SubjectActivityTag" => Box::new(|a| {
                a.subject == text(rule, "Subject") && a.tags.iter().any(|t| t == text(rule, "Activity_Tag"))
            }),
            // home rooms are for the activities of exactly this set or this teacher
            "StudentsSet" => Box::new(|a| matches!(a.sets.as_slice(), [set] if set == text(rule, "Students"))),
            "Teacher" => Box::new(|a| matches!(a.teachers.as_slice(), [one] if one == text(rule, "Teacher"))),
            _ => return false,
        };
        let names = texts(rule, "Room").chain(texts(rule, "Preferred_Room"));
        let rooms: BTreeSet<usize> =
            names.filter_map(|name| self.rooms.find(name)).map(|r| self.first_room + r).collect();
        let real: Vec<usize> =
            texts(rule, "Real_Room").filter_map(|name| self.rooms.find(name)).map(|r| self.first_room + r).collect();
        for (activity, wanted) in self.activities.iter().zip(&mut self.activity_rooms) {
            if !applies(activity) {
                continue;
            }
            if kind.contains("Home") {
                wanted.home.push((rooms.clone(), price));
            } else if price.mandatory {
                wanted.required.push(rooms.clone());
                if !real.is_empty() {
                    wanted.real.clone_from(&real);
                }
            } else {
                wanted.preferred.push((rooms.clone(), price));
            }
        }
        true
    }

    fn add_events(&mut self, capacity: &[i64]) {
        self.activity_rooms.iter_mut().for_each(Rooms::settle_home);
        for (e, activity) in self.activities.iter().enumerate() {
            let rules = &mut self.problem.event_rules[e];
            let times = self.starts[e].iter().copied().collect();
            rules.push((EventRule::StartsAt { times, duration: 0 }, Price::MANDATORY));
            let role = |name: &str, kind, fixed| Role {
                name: name.to_owned(),
                kind,
                fixed,
                workload: activity.duration as f64,
            };
            let mut roles: Vec<Role> = activity.students.iter().map(|&s| role("", STUDENTS, Some(s))).collect();
            let teachers = activity.teachers.iter().filter_map(|name| self.teachers.find(name));
            roles.extend(teachers.map(|t| role("", TEACHERS, Some(self.first_teacher + t))));

            let Rooms { required, preferred, .. } = &self.activity_rooms[e];
            if !required.is_empty() || !preferred.is_empty() {
                let mut allowed = intersection(required.iter())
                    .unwrap_or_else(|| preferred.iter().flat_map(|(rooms, _)| rooms).copied().collect());
                allowed.retain(|room| capacity[room - self.first_room] >= activity.people);
                let is_virtual = |room: &usize| self.virtual_rooms.contains_key(room);
                let virtual_room = allowed.iter().copied().find(is_virtual);
                allowed.retain(|room| !is_virtual(room));
                if let (Some(room), true, false) = (virtual_room, allowed.is_empty(), required.is_empty()) {
                    // one role for each of its sets of real rooms
                    let real = &self.activity_rooms[e].real;
                    for (i, set) in self.virtual_rooms[&room].iter().enumerate() {
                        let name = format!("{REAL}{}", self.problem.resources[room]);
                        let role_at = roles.len();
                        if let Some(&room) = real.get(i) {
                            roles.push(role(&name, ROOMS, Some(room)));
                            continue;
                        }
                        roles.push(role(&name, ROOMS, None));
                        let flags = (0..self.closed.len()).map(|r| set.contains(&r)).collect();
                        rules.push((EventRule::Prefers { role: role_at, allowed: flags }, Price::MANDATORY));
                        rules.push((EventRule::NeedsResource { role: role_at }, Price::MANDATORY));
                    }
                    let (duration, tracked) = (activity.duration, self.tracked[e].clone());
                    self.problem.events.push(Event {
                        id: activity.id.clone(),
                        duration,
                        fixed_time: None,
                        roles,
                        tracked,
                    });
                    continue;
                }
                let position = roles.len();
                let flags = |rooms: &BTreeSet<usize>| (0..self.closed.len()).map(|r| rooms.contains(&r)).collect();
                if required.is_empty() || !preferred.is_empty() || allowed.len() != 1 {
                    roles.push(role(ROOM, ROOMS, None));
                    let rule = EventRule::Prefers { role: position, allowed: flags(&allowed) };
                    rules.push((rule, Price::MANDATORY));
                    if !required.is_empty() {
                        rules.push((EventRule::NeedsResource { role: position }, Price::MANDATORY));
                    }
                    for (rooms, price) in preferred {
                        rules.push((EventRule::Room { role: position, allowed: flags(rooms) }, *price));
                    }
                } else {
                    roles.push(role(ROOM, ROOMS, allowed.first().copied()));
                }
            }
            let duration = activity.duration;
            let tracked = self.tracked[e].clone();
            self.problem.events.push(Event { id: activity.id.clone(), duration, fixed_time: None, roles, tracked });
        }
    }

    /// Students with the same activities become one resource. Those whose activities are all among the activities of
    /// others, and who have no rules of their own, are not needed: the others already keep the activities apart.
    fn merge_students(&mut self) {
        let mut events_of = vec![BTreeSet::new(); self.first_teacher];
        for (e, activity) in self.activities.iter().enumerate() {
            for &students in &activity.students {
                events_of[students].insert(e);
            }
        }
        let rules = &mut self.problem.resource_rules;
        let mut gone = vec![false; self.first_teacher];
        let mut first: HashMap<&BTreeSet<usize>, usize> = HashMap::new();
        for students in 0..self.first_teacher {
            if events_of[students].is_empty() {
                continue;
            }
            let Some(&twin) = first.get(&events_of[students]) else {
                first.insert(&events_of[students], students);
                continue;
            };
            gone[students] = true;
            for (rule, price) in std::mem::take(&mut rules[students]) {
                let same = |(r, p): &&mut (ResourceRule<TimeList>, Price)| {
                    *r == rule && p.mandatory == price.mandatory && p.shape == price.shape
                };
                match rules[twin].iter_mut().find(same) {
                    Some((_, twin_price)) if !price.mandatory => twin_price.weight += price.weight,
                    Some(_) => {}
                    None => rules[twin].push((rule, price)),
                }
            }
        }
        for students in 0..self.first_teacher {
            let own = &events_of[students];
            if gone[students] || own.is_empty() || rules[students].len() > 1 {
                continue;
            }
            let covers =
                |other: usize| !gone[other] && events_of[other].len() > own.len() && own.is_subset(&events_of[other]);
            if (0..self.first_teacher).any(covers) {
                gone[students] = true;
                rules[students].clear();
            }
        }
        for activity in &mut self.activities {
            activity.students.retain(|&students| !gone[students]);
        }
    }
}

/// The activities that the file already locks to a time, with its day and hour.
fn locked_times<'a>(document: &'a roxmltree::Document) -> BTreeSet<(&'a str, &'a str, &'a str)> {
    (document.descendants())
        .filter(|node| node.has_tag_name("ConstraintActivityPreferredStartingTime"))
        .filter(|rule| is_active(rule) && weight(*rule) >= 100.0)
        .map(|rule| {
            let (day, hour) = (either(rule, "Preferred_Day", "Day"), either(rule, "Preferred_Hour", "Hour"));
            (text(rule, "Activity_Id"), day, hour)
        })
        .collect()
}

/// The same file with each time and room as a mandatory rule.
///
/// It does not repeat the times that the file already locks, because FET warns about each repeated rule.
pub(super) fn write(file: &str, problem: &Problem, timetable: &Timetable) -> String {
    let (mut times, mut rooms) = (String::new(), String::new());
    let end = "<Permanently_Locked>false</Permanently_Locked><Active>true</Active><Comments></Comments>";
    let document = roxmltree::Document::parse(file).ok();
    let locked = document.as_ref().map(locked_times).unwrap_or_default();
    for lesson in &timetable.lessons {
        let event = &problem.events[lesson.event];
        let Some((day, hour)) = lesson.start.and_then(|t| problem.times[t].split_once('\t')) else { continue };
        if !locked.contains(&(event.id.as_str(), day, hour)) {
            let _ = writeln!(
                times,
                "<ConstraintActivityPreferredStartingTime><Weight_Percentage>100</Weight_Percentage>\
                 <Activity_Id>{}</Activity_Id><Preferred_Day>{}</Preferred_Day><Preferred_Hour>{}</Preferred_Hour>\
                 {end}</ConstraintActivityPreferredStartingTime>",
                event.id,
                escape(day),
                escape(hour)
            );
        }
        if let Some(whole) = event.roles.iter().find_map(|role| role.name.strip_prefix(REAL)) {
            let real: Vec<String> = (event.roles.iter().zip(&lesson.resources))
                .filter(|(role, _)| role.name.starts_with(REAL))
                .filter_map(|(_, room)| {
                    Some(format!("<Real_Room>{}</Real_Room>", escape(&problem.resources[(*room)?])))
                })
                .collect();
            let _ = writeln!(
                rooms,
                "<ConstraintActivityPreferredRoom><Weight_Percentage>100</Weight_Percentage><Activity_Id>{}</Activity_Id>\
                 <Room>{}</Room><Number_of_Real_Rooms>{}</Number_of_Real_Rooms>{}{end}</ConstraintActivityPreferredRoom>",
                event.id,
                escape(whole),
                real.len(),
                real.concat()
            );
            continue;
        }
        for (role, room) in event.roles.iter().zip(&lesson.resources) {
            if let (None, Some(room)) = (role.fixed, *room) {
                let _ = writeln!(
                    rooms,
                    "<ConstraintActivityPreferredRoom><Weight_Percentage>100</Weight_Percentage>\
                     <Activity_Id>{}</Activity_Id><Room>{}</Room>{end}</ConstraintActivityPreferredRoom>",
                    event.id,
                    escape(&problem.resources[room])
                );
            }
        }
    }
    file.replacen("</Time_Constraints_List>", &format!("{times}</Time_Constraints_List>"), 1).replacen(
        "</Space_Constraints_List>",
        &format!("{rooms}</Space_Constraints_List>"),
        1,
    )
}
