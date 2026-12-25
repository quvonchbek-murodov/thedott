use std::thread;

use markdown::mdast::Node;
use markdown::{ParseOptions, to_mdast};

use crate::services::command_history::is_private;
use crate::services::plain_text::is_hidden;

/// Longer blocks are scripts or logs. They would also be slow to look through each time they are drawn.
const MAX_BLOCK: usize = 16 * 1024;
const MAX_COMMANDS: usize = 50;

/// Quotes in lists in quotes and so on. Showing text needs more memory with each level, and running out of it would end
/// the app.
const MAX_DEPTH: usize = 40;
/// Enough to find out how deep a text is.
const PARSER_STACK: usize = 256 * 1024 * 1024;

/// A command in a code block of a document.
#[derive(Debug, PartialEq)]
pub struct Command {
    /// Where it starts, counted from 0.
    pub line: usize,
    /// Always one line, without control characters.
    pub text: String,
}

/// A command that has been run in a terminal.
pub struct PastStep {
    /// Missing if the shell didn’t tell exactly what was run.
    pub command: Option<String>,
    /// The server, or empty on this Mac.
    pub place: String,
    pub directory: String,
    pub exit_status: Option<i32>,
}

/// Writes down commands so that they can be read, corrected and used again. Those that seem to hold a password or key
/// are left out.
pub fn from_steps(steps: &[PastStep]) -> String {
    let mut text = String::from("# Runbook\n");
    let (mut last, mut is_open) = (None, false);
    for step in steps {
        let command = step.command.as_deref().unwrap_or_default().trim();
        let here = (&step.place, &step.directory);
        let has_failed = step.exit_status.is_some_and(|status| status != 0);
        let left_out = match &step.command {
            None => Some("Something was run here that isn’t known exactly, such as several lines at once."),
            Some(command) => {
                is_private(command).then_some("A command that seems to hold a password or key is left out here.")
            }
        };
        if is_open && (last != Some(here) || has_failed || left_out.is_some() || command.contains("```")) {
            text.push_str("```\n");
            is_open = false;
        }
        if last != Some(here) {
            let place = if step.place.is_empty() { "this Mac" } else { &step.place };
            text.push_str(&format!("\n## On {place}, in {}\n", step.directory));
            last = Some(here);
        }
        if let Some(reason) = left_out {
            text.push_str(&format!("\n{reason}\n"));
        } else if let Some(status) = step.exit_status.filter(|_| has_failed) {
            text.push_str(&format!("\nThis failed with exit status {status}:\n\n{}", block(command)));
        } else if command.contains("```") {
            text.push('\n');
            text.push_str(&block(command));
        } else {
            if !is_open {
                text.push_str("\n```bash\n");
                is_open = true;
            }
            text.push_str(command);
            text.push('\n');
        }
    }
    if is_open {
        text.push_str("```\n");
    }
    text
}

/// A code block of its own, with a fence that the code can’t end.
fn block(code: &str) -> String {
    let longest = code.split(|character| character != '`').map(str::len).max().unwrap_or_default();
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}bash\n{code}\n{fence}\n")
}

/// Whether a Markdown text can be laid out safely. Long texts take a few seconds.
pub fn can_be_laid_out(text: String) -> bool {
    let parser = thread::Builder::new().stack_size(PARSER_STACK).spawn(move || {
        // The same options as the text view’s.
        let options = |has_math| {
            let mut options = ParseOptions::gfm();
            options.constructs.html_flow = false;
            options.constructs.html_text = false;
            options.constructs.math_flow = has_math;
            options.constructs.math_text = has_math;
            options
        };
        let Ok(root) = to_mdast(&text, &options(true)) else { return false };
        is_shallow(&root, |node| {
            // The text view reads this as ordinary text in the end.
            let position = node.position().filter(|_| matches!(node, Node::InlineMath(_)));
            let Some(inner) = position.and_then(|place| text.get(place.start.offset..place.end.offset)) else {
                return true;
            };
            to_mdast(inner, &options(false)).is_ok_and(|inner| is_shallow(&inner, |_| true))
        })
    });
    parser.is_ok_and(|parser| parser.join().unwrap_or(false))
}

fn is_shallow(root: &Node, is_fine: impl Fn(&Node) -> bool) -> bool {
    let mut nodes = vec![(root, 0)];
    while let Some((node, depth)) = nodes.pop() {
        if depth > MAX_DEPTH || !is_fine(node) {
            return false;
        }
        nodes.extend(node.children().into_iter().flatten().map(|child| (child, depth + 1)));
    }
    true
}

/// The commands in a code block, each to be run on its own, or `None` if the block isn’t for a shell. There are none
/// if the block can’t be taken apart safely, for example because of a here-document or a loop over several lines.
pub fn commands(language: Option<&str>, code: &str) -> Option<Vec<Command>> {
    let language = language.unwrap_or_default().to_lowercase();
    if !matches!(language.as_str(), "" | "sh" | "bash" | "zsh" | "shell" | "console") || code.trim().is_empty() {
        return None;
    }
    if code.len() > MAX_BLOCK {
        return Some(Vec::new());
    }
    let code = code.replace("\r\n", "\n");
    if code.contains(is_hidden) {
        return Some(Vec::new());
    }
    let mut lines = code.lines().map(str::trim_start).filter(|line| !line.is_empty() && !line.starts_with('#'));
    let is_console = language == "console" || lines.next().is_some_and(|line| line.starts_with("$ "));
    let commands = if is_console { after_prompts(&code) } else { split(&code) };
    Some(commands.filter(|commands| commands.len() <= MAX_COMMANDS).unwrap_or_default())
}

/// The commands behind a `$ `, leaving out what they printed.
fn after_prompts(code: &str) -> Option<Vec<Command>> {
    let mut commands = Vec::new();
    let mut lines = code.lines().enumerate();
    while let Some((line, text)) = lines.next() {
        let Some(command) = text.trim_start().strip_prefix("$ ") else { continue };
        let mut command = command.to_string();
        while command.ends_with('\\') {
            // A `>` may be the shell asking for more or part of the command.
            let (_, more) = lines.next().filter(|(_, more)| !more.trim_start().starts_with('>'))?;
            command = format!("{command}\n{more}");
        }
        commands.extend(split(&command)?.into_iter().map(|command| Command { line: line + command.line, ..command }));
    }
    Some(commands)
}

/// Splits a script into its commands, one for each line, without comments. Gives up on anything that goes on in the
/// next line other than after a backslash.
fn split(code: &str) -> Option<Vec<Command>> {
    let mut commands = Vec::new();
    let (mut line, mut start) = (0, 0);
    let mut text = String::new();
    // The quotes and brackets around this place. A `$` stands for `$'…'`.
    let mut around: Vec<char> = Vec::new();
    // Counts `if`, `for` and the like that haven’t ended yet.
    let mut open = 0_usize;
    let mut word = String::new();
    let mut is_first_word = true;
    let mut characters = code.chars().chain(['\n']).peekable();
    while let Some(character) = characters.next() {
        let quote = around.last().copied().filter(|around| matches!(around, '\'' | '"' | '$'));
        if character == '\\' && quote != Some('\'') {
            match characters.next()? {
                '\n' => {
                    // The end of the block.
                    characters.peek()?;
                    line += 1;
                    if quote.is_none() {
                        let is_apart = characters.next_if(|next| matches!(next, ' ' | '\t')).is_some();
                        while characters.next_if(|next| matches!(next, ' ' | '\t')).is_some() {}
                        if is_apart && !text.ends_with(' ') {
                            text.push(' ');
                        }
                    }
                }
                // Most likely meant to continue the line, which it doesn’t.
                ' ' | '\t' if quote.is_none() && matches!(characters.peek(), Some(' ' | '\t' | '\n')) => return None,
                '\t' => return None,
                escaped => {
                    text.extend(['\\', escaped]);
                    word.extend(['\\', escaped]);
                }
            }
            continue;
        }
        if let Some(quote) = quote {
            // A tab would arrive as a space.
            if matches!(character, '\n' | '\t') {
                return None;
            }
            text.push(character);
            match character {
                '\'' if quote != '"' => _ = around.pop(),
                '"' if quote == '"' => _ = around.pop(),
                '`' if quote == '"' => around.push('`'),
                '$' if quote == '"' => {
                    if let Some(bracket) = characters.next_if(|next| matches!(next, '(' | '{')) {
                        text.push(bracket);
                        around.push(bracket);
                        is_first_word = bracket == '(';
                    }
                }
                _ => {}
            }
            continue;
        }
        if character == '#' && word.is_empty() {
            while characters.next_if(|next| *next != '\n').is_some() {}
            continue;
        }
        if character.is_whitespace() || matches!(character, ';' | '|' | '&' | '(' | ')' | '`') {
            if is_first_word && !word.is_empty() {
                match word.as_str() {
                    "if" | "for" | "while" | "until" | "case" | "select" => open += 1,
                    "fi" | "done" | "esac" => open = open.checked_sub(1)?,
                    "then" | "elif" | "else" | "do" if open == 0 => return None,
                    _ => {}
                }
                is_first_word = matches!(
                    word.as_str(),
                    "if" | "while" | "until" | "then" | "elif" | "else" | "do" | "!" | "{" | "time"
                );
            }
            word.clear();
            is_first_word |= !matches!(character, ' ' | '\t');
        } else {
            word.push(character);
        }
        match character {
            '\n' => {
                let command = text.trim();
                let is_part = command.starts_with(['|', '&', ';']) || command.ends_with('|') || command.ends_with("&&");
                if !around.is_empty() || open > 0 || is_part {
                    return None;
                }
                if !command.is_empty() {
                    commands.push(Command { line: start, text: command.into() });
                }
                text.clear();
                line += 1;
                start = line;
                continue;
            }
            '<' if characters.next_if_eq(&'<').is_some() => {
                // Three of them are followed by the text itself, two by lines of it.
                characters.next_if_eq(&'<')?;
                text.push_str("<<");
            }
            '\'' if text.ends_with('$') => around.push('$'),
            '\'' | '"' | '(' | '{' => around.push(character),
            '`' if around.last() == Some(&'`') => _ = around.pop(),
            '`' => around.push('`'),
            ')' if around.pop() != Some('(') => return None,
            '}' if around.pop() != Some('{') => return None,
            _ => {}
        }
        text.push(if character == '\t' { ' ' } else { character });
    }
    Some(commands)
}
