//! Tells how many mandatory rules the best timetable breaks, and keeps it in a file, while the search goes on.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::problem::MANDATORY;
use crate::{File, Lesson, judge};

/// The least cost of any thread, since the program began.
static BEST: AtomicI64 = AtomicI64::new(i64::MAX);
/// Timetables with fewer broken rules than this are kept: one less than the last one, or none.
static WANTED: AtomicI64 = AtomicI64::new(0);
/// The last timetable to keep, with its broken rules.
static KEPT: Mutex<Option<(i64, Vec<Lesson>)>> = Mutex::new(None);

/// From this many broken rules down, every change is told at once. Above, one each few seconds.
const FEW: i64 = 20;

/// A thread has a timetable of this cost.
pub(crate) fn tell(cost: i64, lessons: impl FnOnce() -> Vec<Lesson>) {
    BEST.fetch_min(cost, Relaxed);
    let errors = cost / MANDATORY;
    if errors < WANTED.load(Relaxed)
        && let Ok(mut kept) = KEPT.lock()
        && errors < WANTED.load(Relaxed)
    {
        WANTED.store(errors, Relaxed);
        *kept = Some((errors, lessons()));
    }
}

/// Writes `progress SECONDS ERRORS` to the standard error when it changes, and at least once a minute.
pub(crate) fn watch() {
    std::thread::spawn(|| {
        let start = Instant::now();
        let (mut told, mut last) = (i64::MAX, 0);
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let best = BEST.load(Relaxed);
            if best == i64::MAX {
                continue;
            }
            let (errors, now) = (best / MANDATORY, start.elapsed().as_secs());
            let is_news = errors != told && (errors <= FEW || now >= last + 5);
            if is_news || now >= last + 60 {
                eprintln!("progress {now} {errors}");
                (told, last) = (errors, now);
            }
        }
    });
}

/// Writes the best timetable next to `output` each time it breaks fewer rules, from `most` down, and removes the one
/// before. `text` is the file with the problem.
pub(crate) fn keep(most: i64, text: String, output: &Path) {
    WANTED.store(most + 1, Relaxed);
    let output = output.to_path_buf();
    std::thread::spawn(move || {
        let Ok(file) = File::parse(&text) else { return };
        let mut before: Option<PathBuf> = None;
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let Some((errors, lessons)) = KEPT.lock().ok().and_then(|mut kept| kept.take()) else { continue };
            let stem = output.file_stem().unwrap_or_default().to_string_lossy();
            let path = output.with_file_name(format!("{stem}_{errors}errors.fet"));
            let half = path.with_extension("part");
            let written = std::fs::write(&half, file.with_timetable(&judge(&file.problem, lessons)))
                .and_then(|()| std::fs::rename(&half, &path));
            match written {
                Ok(()) => {
                    if let Some(before) = before.replace(path) {
                        let _ = std::fs::remove_file(before);
                    }
                }
                Err(e) => eprintln!("bellwise: {}: {e}", path.display()),
            }
        }
    });
}
