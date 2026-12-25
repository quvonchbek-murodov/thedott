use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::Value;

use super::{END, claude, entries, inside, is_id, part, text};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// What Claude Code does if nothing is set.
const DEFAULT_DAYS: f64 = 30.0;
/// So many days ahead there is still time to do something about it.
const NOTICE_DAYS: f64 = 7.0;
const LARGEST_SETTINGS: u64 = 4 * 1024 * 1024;
/// More are hardly worth reading for a number.
const MOST_READ: usize = 500;

/// The conversations that Claude Code is about to delete because of their age.
#[derive(Clone, Debug, PartialEq)]
pub struct Leaving {
    pub count: usize,
    /// How long it keeps them, in days.
    pub kept_days: f64,
    /// The user’s settings of Claude Code, which can change that.
    pub settings: PathBuf,
    pub has_settings: bool,
}

/// The one setting that matters here. The others may be nobody’s business.
#[derive(Default, Deserialize)]
struct Settings {
    #[serde(rename = "cleanupPeriodDays")]
    days: Option<Value>,
}

/// What Claude Code deletes in the next days, going by the settings of the user. Those of a project or an organization
/// can say something else. Blocks while it reads.
pub fn leaving() -> Option<Leaving> {
    let settings = claude::folder().join("settings.json");
    let has_settings = settings.exists();
    let kept_days = if has_settings { kept_days(&settings)? } else { DEFAULT_DAYS };
    let now = SystemTime::now();
    let is_leaving = |path: &PathBuf| {
        let used = path.metadata().and_then(|about| about.modified()).ok();
        let age = used.and_then(|used| now.duration_since(used).ok());
        age.is_some_and(|age| age.as_secs_f64() / DAY.as_secs_f64() > kept_days - NOTICE_DAYS)
    };
    let files = inside(&claude::folder().join("projects")).flat_map(|project| inside(&project));
    let conversations = files.filter(|path| {
        let id = path.file_stem().and_then(|name| name.to_str());
        path.extension().is_some_and(|extension| extension == "jsonl") && id.is_some_and(is_id)
    });
    let count = conversations.filter(is_leaving).take(MOST_READ).filter(is_deleted_by_age).count();
    (count > 0).then_some(Leaving { count, kept_days, settings, has_settings })
}

/// `None` if the settings can’t be understood, because Claude Code then deletes nothing.
fn kept_days(settings: &PathBuf) -> Option<f64> {
    let mut contents = Vec::new();
    File::open(settings).ok()?.take(LARGEST_SETTINGS).read_to_end(&mut contents).ok()?;
    match serde_json::from_slice::<Settings>(&contents).ok()?.days {
        Some(days) => days.as_f64().filter(|days| *days >= 1.0),
        None => Some(DEFAULT_DAYS),
    }
}

/// Whether it is one that the user can continue in a terminal. What was last used in Claude Desktop is kept, and what a
/// script started isn’t missed.
fn is_deleted_by_age(path: &PathBuf) -> bool {
    let end = File::open(path).ok().and_then(|mut file| {
        let length = file.metadata().ok()?.len();
        part(&mut file, length.saturating_sub(END), END)
    });
    let Some(end) = end else { return false };
    let place = entries(&end).rev().find_map(|entry| text(&entry, "entrypoint"));
    !place.is_some_and(|place| place.starts_with("claude-desktop") || place.starts_with("sdk"))
}
