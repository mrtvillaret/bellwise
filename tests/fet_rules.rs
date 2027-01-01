//! Every time rule of FET that the reader knows, with the cost that FET itself counts.
//!
//! Each line of the data is a small timetable with one rule. Its cost comes from fet-cl 7.14.1, with every time locked:
//! the days, the soft conflicts or `refused`, the lessons (teacher, class, tag, duration, start), and the rule.

use bellwise::{File, Lesson, judge};

const CASES: &str = include_str!("data/fet_rules.tsv");
const HOURS: usize = 6;

/// The file of a case, with its lessons.
fn school(days: usize, lessons: &str, rule: &str) -> (File, Vec<Lesson>) {
    let names = |tag: &str, names: &[String]| {
        names.iter().map(|n| format!("<{tag}><Name>{n}</Name></{tag}>")).collect::<String>()
    };
    let numbered = |letter: &str, count: usize| (0..count).map(|n| format!("{letter}{n}")).collect::<Vec<_>>();
    let (mut activities, mut placed) = (String::new(), vec![]);
    for (event, lesson) in lessons.split(' ').enumerate() {
        let [teacher, class, tag, duration, start] = lesson.split(':').collect::<Vec<_>>()[..] else {
            panic!("a lesson has five fields: {lesson}")
        };
        let tag = if tag.is_empty() { String::new() } else { format!("<Activity_Tag>{tag}</Activity_Tag>") };
        activities += &format!(
            "<Activity><Teacher>{teacher}</Teacher><Subject>S</Subject>{tag}<Students>{class}</Students>\
             <Duration>{duration}</Duration><Id>{}</Id><Activity_Group_Id>0</Activity_Group_Id><Active>true</Active>\
             </Activity>",
            event + 1
        );
        let (duration, start) = (duration.parse().unwrap(), Some(start.parse().unwrap()));
        placed.push(Lesson { event, duration, start, resources: vec![] });
    }
    // each day of the file is a morning or an afternoon when there are six
    let mode = if days == 6 { "Mornings_Afternoons" } else { "Official" };
    let teachers: Vec<String> = (1..4).map(|n| format!("T{n}")).collect();
    let text = format!(
        "<fet version=\"7.14.1\"><Mode>{mode}</Mode><Institution_Name>x</Institution_Name><Days_List>{}</Days_List>\
         <Hours_List>{}</Hours_List><Teachers_List>{}</Teachers_List><Students_List>{}</Students_List>\
         <Activities_List>{activities}</Activities_List><Rooms_List></Rooms_List>\
         <Time_Constraints_List>{rule}</Time_Constraints_List><Space_Constraints_List></Space_Constraints_List></fet>",
        names("Day", &numbered("D", days)),
        names("Hour", &numbered("H", HOURS)),
        names("Teacher", &teachers),
        ["A", "B"].map(|n| format!("<Year><Name>{n}</Name><Number_of_Students>9</Number_of_Students></Year>")).concat(),
    );
    let file = File::parse(&text).unwrap();
    for lesson in &mut placed {
        lesson.resources = file.problem.events[lesson.event].roles.iter().map(|role| role.fixed).collect();
    }
    (file, placed)
}

#[test]
fn counts_every_rule_as_fet_does() {
    let mut wrong = vec![];
    for (line, case) in CASES.lines().enumerate() {
        let [days, expected, lessons, rule] = case.split('\t').collect::<Vec<_>>()[..] else {
            panic!("line {}: a case has four fields", line + 1)
        };
        let (file, lessons) = school(days.parse().unwrap(), lessons, rule);
        let name = rule[1..].split('>').next().unwrap();
        if !file.problem.ignored.is_empty() {
            wrong.push(format!("line {}: {name} is not known: {:?}", line + 1, file.problem.ignored));
            continue;
        }
        let cost = judge(&file.problem, lessons).cost;
        let is_equal = match expected.parse::<f64>() {
            #[allow(clippy::cast_precision_loss)]
            Ok(soft) => cost.is_valid() && (cost.optional as f64 * file.problem.optional_unit - soft).abs() < 0.001,
            Err(_) => !cost.is_valid(),
        };
        if !is_equal {
            wrong.push(format!("line {}: {name}: FET {expected}, bellwise {cost:?}", line + 1));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
