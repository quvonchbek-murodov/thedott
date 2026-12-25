use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;

use super::{Answer, Answers, Kept, Source, Tokens, utc};
use crate::services::agent_sessions::opencode::{Rows, database};

pub(super) const SOURCE: Source = Source { agent: "OpenCode", kept: Kept::Database(read) };

/// The same as in `packages/core/src/session/stats.ts`, and also what making a conversation shorter took. A fork begins
/// with copies of older answers, which don’t count again.
const ANSWERS: &str = "SELECT json_object('id', message.id, 'seconds', message.time_created / 1000, \
        'directory', session.directory, 'model', json_extract(message.data, '$.model.id'), \
        'input', json_extract(message.data, '$.tokens.input'), 'output', json_extract(message.data, '$.tokens.output'), \
        'reasoning', json_extract(message.data, '$.tokens.reasoning'), \
        'cache_read', json_extract(message.data, '$.tokens.cache.read'), \
        'cache_written', json_extract(message.data, '$.tokens.cache.write')) \
    FROM session_message AS message JOIN session_v2 AS session ON session.id = message.session_id \
    WHERE message.time_created >= {start} AND message.type IN ('assistant', 'compaction') \
        AND json_valid(message.data) AND json_extract(message.data, '$.tokens.input') IS NOT NULL \
        AND (session.fork_session_id IS NULL OR message.time_created >= session.time_created);";

#[derive(Deserialize)]
struct Row {
    id: String,
    seconds: i64,
    directory: String,
    model: Option<String>,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_written: u64,
}

fn read(start: i64, is_cancelled: &AtomicBool, answers: &mut Answers) {
    let question = ANSWERS.replace("{start}", &start.saturating_mul(1000).to_string());
    let Some(rows) = database().filter(|path| path.is_file()).and_then(|path| Rows::ask(&path, &question)) else {
        return;
    };
    let rows = BufReader::new(rows).lines().map_while(Result::ok);
    for row in rows.take_while(|_| !is_cancelled.load(Ordering::Relaxed)) {
        let Ok(row) = serde_json::from_str::<Row>(&row) else { continue };
        let Some(timestamp) = utc(row.seconds) else { continue };
        let tokens = Tokens {
            input: row.input,
            output: row.output.saturating_add(row.reasoning),
            cache_written: row.cache_written,
            cache_read: row.cache_read,
        };
        let model = row.model.unwrap_or_else(|| "Unknown".into());
        answers.add(row.id, Answer { timestamp, directory: row.directory, model, tokens });
    }
}
