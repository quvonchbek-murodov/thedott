use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::services::code_changes::{ChangeKind, ChangedFile, LineKind};
use crate::services::pattern::built_in;
use crate::services::review_hints::gained;

/// With a number, date or hash in the name, as the usual tools for migrations have it. The others in such a folder are
/// meant to be changed, such as `schema.rb` and the repeatable ones of Flyway.
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?x) (^|/)( (?i:migrations?|migrate|changesets?|changelogs?|drizzle)/([^/]+/)*?[VU]?\d[^/]*
        ( /(migration|up|down)\.sql | \.(sql|py|rb|php|[cm]?[jt]s|go|exs|cs|ya?ml|xml) )
        | versions/([0-9a-f]{10,}|\d+)_[^/]+\.py )$",
    )
});
/// Undoes a migration, so it has to delete things.
static DOWN_FILE: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"([._-]|/)(down|undo|rollback)\.\w+$|(^|/)U\d[^/]*\.sql$"));
/// Where the part begins that undoes the migration, in files with both.
static DOWN: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?xi) ^\s*--\s*(\+(goose|migrate)\s+down|migrate:down)\b | ^\s*def\s+(self\.)?(down|downgrade)\b
        | \b(function|void)\s+down\s*\( | \bfunc\s+down\w*\( | \b(exports\.|const\s+|async\s+|public\s+)down\b
        | ^\s*down\s*[:(] | \bdir(ection)?\.down\b | \breverse_sql\b | <rollback\s*> | ^\s*(-\s*)?rollback\s*:",
    )
});
static UP: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?xi) ^\s*--\s*(\+(goose|migrate)\s+up|migrate:up|changeset)\b | ^\s*def\s+(self\.)?(up|upgrade|change)\b
        | \b(function|void)\s+up\s*\( | \bfunc\s+up\w*\( | \b(exports\.|const\s+|async\s+|public\s+)up\b
        | ^\s*up\s*[:(] | \bdir(ection)?\.up\b | \bmigrations\.\w+\( | </rollback> | <changeset\b | ^\s*-\s*changeset\s*:",
    )
});
static COMMENT: LazyLock<Regex> = LazyLock::new(|| built_in(r"^\s*(--|\#|//|\*|/\*([^*]|\*+[^*/])*(\*+/\s*)?$)"));
/// Ecto takes what undoes a command as a second text.
static FIRST_TEXT: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*execute[\s(]+"(?:[^"\\]|\\.)*","#));
/// In SQL, and in what Alembic, Django, Rails, Laravel, Knex, Sequelize, TypeORM, Ecto, Liquibase and Entity Framework
/// call it.
static DROPS: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?x) (?i:\bdrop(_if_exists)?\s+(table|column|schema|database)\b)
        | \b(\w+_)?op\.drop_(table|column)\( | \bmigrations\.(RemoveField|DeleteModel)\(
        | \b(drop_table|drop_join_table|remove_columns?|remove_reference|remove_belongs_to|remove_timestamps)[\s(]+[:\x22']
        | \bt\.remove(_(references|belongs_to|timestamps))?\b | ^\s*remove(_if_exists)?[\s(]+:
        | \b[dD]rop(Table|Columns?|IfExists|TableIfExists|ConstrainedForeignId|SoftDeletes|Timestamps|Morphs|RememberToken)(Tz)?\(
        | \bSchema::drop\( | \bremoveColumn\( | <drop(Table|Column)\b | ^\s*-\s*drop(Table|Column)\s*:",
    )
});
/// It is also the name of a right on a table, and of an event.
static TRUNCATES: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"(?i)(?:^|[;"'`(])\s*truncate\s+(?:table\s+)?["`\[]?([\w\p{L}]+)"#));
static ALTERS: LazyLock<Regex> = LazyLock::new(|| built_in(r"(?i)\balter\s+table\b[^;]*"));
/// `COLUMN` can be left out in some databases.
static DROPPED_PART: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"(?i)\bdrop\s+(?:if\s+exists\s+)?["`\[]?([\w\p{L}]+)"#));
/// Parts of a table that hold no data.
const WITHOUT_DATA: [&str; 11] =
    ["constraint", "index", "key", "primary", "foreign", "unique", "check", "default", "not", "identity", "expression"];
static DROPPED_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r#"(?i)\bdrop\s+table\s+(?:if\s+exists\s+)?(?:["`\[]?[\w\p{L}]+["`\]]?\.)?["`\[]?([\w\p{L}]+)"#)
});
static NEW_NAME: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"(?i)(?:\brename\s+to\s+["`\[]?|\bsp_rename\s+N?'[^']*'\s*,\s*N?')([\w\p{L}]+)"#));
/// Only if all of it is on one line. A longer one can have its condition further down.
static ALL_ROWS: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?i)\b(delete\s+from\s+\S+|update\s+\S+\s+set\s[^;]*);"));
static CONDITION: LazyLock<Regex> = LazyLock::new(|| built_in(r"(?i)\bwhere\b"));

/// What can lose data in a migration of a database, or keep it from running where an earlier one has run.
pub(super) fn hints(file: &ChangedFile) -> Vec<String> {
    if !FILE.is_match(&file.path) {
        return Vec::new();
    }
    let mut hints = Vec::new();
    match file.kind {
        ChangeKind::Added => {}
        ChangeKind::Deleted => return vec!["Deletes an existing migration".into()],
        ChangeKind::Modified | ChangeKind::Renamed => hints.push("Changes an existing migration".into()),
    }
    if DOWN_FILE.is_match(&file.path) {
        return hints;
    }
    let ends = ends(file);
    let part = |place: usize, text: &str| (!COMMENT.is_match(text)).then(|| text[..ends[place]].to_string());
    // SQLite can’t change some things of a table, so its rows move to a new one that then gets the name of the old one.
    let added = file.lines.iter().filter(|line| line.kind == LineKind::Added);
    let rebuilt: HashSet<&str> =
        added.filter_map(|line| Some(NEW_NAME.captures(&line.text)?.get(1)?.as_str())).collect();
    let drops = |text: &str| {
        let is_rebuilt = DROPPED_TABLE.captures(text).is_some_and(|table| rebuilt.contains(&table[1]));
        let mut parts = ALTERS.find_iter(text).flat_map(|change| DROPPED_PART.captures_iter(change.as_str()));
        let mut drops_part = || parts.any(|part| !WITHOUT_DATA.iter().any(|other| part[1].eq_ignore_ascii_case(other)));
        let truncates = || TRUNCATES.captures(text).is_some_and(|table| !table[1].eq_ignore_ascii_case("on"));
        !is_rebuilt && (DROPS.is_match(text) || truncates() || drops_part())
    };
    if gained(file, |place, text| part(place, text).is_some_and(|text| drops(&text))) > 0 {
        hints.push("Deletes tables, columns or their data".into());
    }
    let is_for_all = |text: &str| ALL_ROWS.find_iter(text).any(|found| !CONDITION.is_match(found.as_str()));
    if gained(file, |place, text| part(place, text).is_some_and(|text| is_for_all(&text))) > 0 {
        hints.push("Changes all rows of a table".into());
    }
    hints
}

/// How much of each line belongs to the migration and not to what undoes it.
fn ends(file: &ChangedFile) -> Vec<usize> {
    // Between two sections, git names the function only for some languages. Then it is better to say nothing.
    let is_unclear = file.kind != ChangeKind::Added && !file.path.ends_with(".py");
    let is_sql = file.path.ends_with(".sql");
    let (mut is_down, mut is_comment) = (false, false);
    let ends = file.lines.iter().map(|line| {
        if line.kind == LineKind::Section {
            (is_down, is_comment) = (is_unclear, false);
        }
        let was_comment = is_comment;
        if is_sql && let Some(mark) = line.text.rfind("/*").max(line.text.rfind("*/")) {
            is_comment = line.text[mark..].starts_with("/*");
        }
        if was_comment {
            return 0;
        }
        let was_down = is_down;
        if let Some(down) = DOWN.find(&line.text) {
            is_down = !UP.is_match(&line.text[down.end()..]);
            return if was_down { 0 } else { down.start() };
        }
        if UP.is_match(&line.text) {
            is_down = false;
        }
        let end = FIRST_TEXT.find(&line.text).map_or(line.text.len(), |text| text.end());
        if is_down { 0 } else { end }
    });
    ends.collect()
}
