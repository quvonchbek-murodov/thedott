use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

use super::{AgentSession, Source, text, title};
use crate::services::{app_paths, processes};

const RESUME_COMMAND: &str = "opencode --session";
/// Part of macOS.
const SQLITE: &str = "/usr/bin/sqlite3";
/// Ids are 30 letters long, but a script can choose longer ones.
const LONGEST_ID: usize = 64;

/// Conversations that were begun by the user and are not put away, the latest first: `SessionTable` in
/// `packages/core/src/session/sql.ts`, as of version 2.6. Version 1 had other tables, which version 2 takes over.
/// Until there is a title, it is empty or as in `packages/util/src/session-title-fallback.ts`.
const RECENT: &str = "SELECT json_object('id', id, 'directory', directory, 'used', time_updated, \
    'title', CASE WHEN title NOT GLOB 'New session - [0-9][0-9][0-9][0-9]-*' THEN substr(title, 1, 1000) END, \
    'request', (SELECT substr(json_extract(data, '$.text'), 1, 1000) FROM session_message \
        WHERE session_id = session_v2.id AND type = 'user' AND json_valid(data) ORDER BY seq LIMIT 1)) \
    FROM session_v2 WHERE parent_id IS NULL AND time_archived IS NULL ORDER BY time_updated DESC;";

/// What was said in a conversation: `SourceView` in `packages/core/src/session/search-index.ts`. Answers are in the
/// messages or, since October 2026, in a table of their own. That comes last because older versions don’t have it.
/// Long texts are cut off as they are there, because they are nearly always a log or a file.
const SAID: &str = "SELECT json_object('text', substr(json_extract(data, '$.text'), 1, 65536)) FROM session_message \
    WHERE session_id = '{id}' AND type = 'user' AND json_valid(data) ORDER BY seq; \
    SELECT json_object('text', substr(json_extract(content.value, '$.text'), 1, 65536)) FROM session_message AS message, \
        json_each(CASE WHEN json_valid(message.data) THEN message.data ELSE '{}' END, '$.content') AS content \
    WHERE message.session_id = '{id}' AND message.type = 'assistant' \
        AND CASE content.type WHEN 'object' THEN json_extract(content.value, '$.type') END = 'text' ORDER BY message.seq, content.key; \
    SELECT json_object('text', substr(json_extract(part.data, '$.text'), 1, 65536)) FROM session_part AS part \
        JOIN session_message AS message ON message.id = part.message_id \
    WHERE part.session_id = '{id}' AND part.type = 'text' AND json_valid(part.data) \
    ORDER BY message.seq, part.ordinal;";

/// The names of all conversations that can be on the screen.
const NAMES: &str = "SELECT json_object('id', id, 'directory', directory, 'title', title) FROM session_v2 \
    WHERE parent_id IS NULL AND time_archived IS NULL AND title IS NOT NULL;";

/// What the last answer took up, or nothing if the conversation was made shorter since then. What the user has undone
/// but could bring back doesn’t count.
const LAST_SIZE: &str = "SELECT CASE type WHEN 'assistant' THEN json_extract(data, '$.tokens.input') \
        + json_extract(data, '$.tokens.output') + json_extract(data, '$.tokens.reasoning') \
        + json_extract(data, '$.tokens.cache.read') + json_extract(data, '$.tokens.cache.write') END \
    FROM session_message WHERE session_id = '{id}' AND type IN ('assistant', 'compaction') AND json_valid(data) \
        AND (json_extract(data, '$.tokens.input') > 0 OR json_extract(data, '$.status') = 'completed') \
        AND seq < ifnull((SELECT undone.seq FROM session_v2 JOIN session_message AS undone \
            ON undone.id = CASE WHEN json_valid(revert) THEN json_extract(revert, '$.messageID') END \
            WHERE session_v2.id = '{id}'), 9e18) \
    ORDER BY seq DESC LIMIT 1;";

/// What stands before the name of a conversation in the title of the window, and how many letters of it there are:
/// `packages/tui/src/app.tsx`.
const TITLE_START: &str = "OC | ";
const CUT_SIGN: char = '…';

/// OpenCode keeps its conversations in a database. It says itself what it is doing, as `ProgramStatus` understands.
pub(super) const SOURCE: Source = Source { agent: "OpenCode", resume_command: RESUME_COMMAND, recent, open, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let Some(path) = database().filter(|path| path.is_file()) else { return Vec::new() };
    let Some(rows) = Rows::ask(&path, RECENT) else { return Vec::new() };
    let rows = BufReader::new(rows).lines().map_while(Result::ok);
    rows.filter_map(|row| read(source, &path, &serde_json::from_str(&row).ok()?)).take(limit).collect()
}

fn read(source: &'static Source, path: &Path, row: &Value) -> Option<AgentSession> {
    let id = text(row, "id").filter(|id| is_id(id))?;
    let title = title(&text(row, "title").or_else(|| text(row, "request"))?)?;
    let directory = text(row, "directory")?;
    let used = UNIX_EPOCH.checked_add(Duration::from_millis(row.get("used")?.as_u64()?))?;
    let is_folder = Path::new(&directory).is_absolute() && Path::new(&directory).is_dir();
    is_folder.then(|| AgentSession { source, path: path.into(), id, title, directory, branch: None, used })
}

fn open(session: &AgentSession) -> Option<Box<dyn Read>> {
    let rows = Rows::ask(&session.path, &SAID.replace("{id}", &session.id))?;
    Some(Box::new(rows))
}

fn said(row: &Value) -> Vec<String> {
    text(row, "text").into_iter().collect()
}

/// An id becomes part of a command and of a question to the database, so it has to be one.
fn is_id(id: &str) -> bool {
    id.starts_with("ses")
        && id.len() <= LONGEST_ID
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `databasePath` in `packages/cli/src/database-path.ts`, in the folder of `packages/util/src/global-roots.ts`.
pub(in crate::services) fn database() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|folder| !folder.is_empty());
    let data = data.map_or_else(|| app_paths::home().join(".local/share"), PathBuf::from).join("opencode");
    let name = std::env::var_os("OPENCODE_DB").unwrap_or_else(|| "opencode.db".into());
    (name != ":memory:").then(|| data.join(name))
}

/// A conversation in the database.
pub(in crate::services) struct Place {
    database: PathBuf,
    id: String,
}

impl Place {
    /// What the database answers to a question about this conversation, in which `{id}` stands for it.
    pub(in crate::services) fn ask(&self, question: &str) -> Option<Rows> {
        Rows::ask(&self.database, &question.replace("{id}", &self.id))
    }

    pub(super) fn size(&self) -> Option<u64> {
        let mut answer = String::new();
        self.ask(LAST_SIZE)?.read_to_string(&mut answer).ok()?;
        answer.trim().parse().ok()
    }
}

/// The conversation that a running OpenCode shows. Only the title of its window tells, so there is none if several in
/// the same folder are called the same, or if it has no name yet.
pub(super) fn conversation_in(process: i32, window_title: &str) -> Option<Place> {
    let shown = window_title.strip_prefix(TITLE_START)?;
    // It cuts without regard to letters that are made of two parts.
    let start = shown.strip_suffix(CUT_SIGN).map(|start| start.trim_end_matches(char::REPLACEMENT_CHARACTER));
    let is_shown = |name: &str| name == shown || start.is_some_and(|start| name.starts_with(start));
    let folder = processes::folder(process)?;
    let database = database().filter(|path| path.is_file())?;
    let names = BufReader::new(Rows::ask(&database, NAMES)?).lines().map_while(Result::ok);
    let mut ids = names.filter_map(|row| {
        let row: Value = serde_json::from_str(&row).ok()?;
        let is_here = Path::new(&text(&row, "directory")?) == folder;
        text(&row, "id").filter(|id| is_here && is_id(id) && text(&row, "title").is_some_and(|name| is_shown(&name)))
    });
    let id = ids.next()?;
    let is_only = ids.next().is_none();
    drop(ids);
    is_only.then_some(Place { database, id })
}

/// The command that goes on with what the OpenCode with this process number shows.
pub(super) fn continue_command(process: i32, window_title: &str) -> Option<String> {
    conversation_in(process, window_title).map(|place| format!("{RESUME_COMMAND} {}", place.id))
}

/// What a database answers, one row in each line.
pub(in crate::services) struct Rows(Child);

impl Rows {
    /// Nothing is ever written, not even the files that SQLite puts next to a database. `question` must not contain
    /// anything that wasn’t checked.
    pub(in crate::services) fn ask(database: &Path, question: &str) -> Option<Self> {
        let mut log = database.as_os_str().to_owned();
        log.push("-wal");
        // While OpenCode runs, the latest changes are in a file of their own. Without one, nothing is about to change.
        let access = if Path::new(&log).exists() { "mode=ro&readonly_shm=1" } else { "immutable=1" };
        let mut command = Command::new(SQLITE);
        // The user’s own settings for SQLite could change how the answer looks.
        command.args(["-init", "/dev/null", "-batch", "-safe", "-readonly", "-list", "-noheader"]);
        // OpenCode may be tidying up at this moment.
        command.args(["-cmd", ".timeout 1000"]);
        command.arg(format!("file:{}?{access}", in_address(database))).arg(question);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok().map(Self)
    }
}

impl Read for Rows {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.stdout.as_mut().map_or(Ok(0), |output| output.read(buffer))
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // Fails only if it has ended.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A path as part of an address, where some letters mean something else.
fn in_address(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes().iter();
    let written = bytes.map(|byte| match byte {
        b'/' | b'.' | b'-' | b'_' => char::from(*byte).to_string(),
        byte if byte.is_ascii_alphanumeric() => char::from(*byte).to_string(),
        byte => format!("%{byte:02X}"),
    });
    written.collect()
}
