use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

/// Blanks look like `{{name}}` or `{{name=value to start from}}`. Templates of Go, Helm and Docker have a dot or words
/// of their own in there, and those of GitHub a `$` in front.
static BLANK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\$?)\{\{[ \t]*([A-Za-z][\w -]{0,39}?)[ \t]*(?:=([^{}\n]*))?\}\}")
        .expect("the built-in pattern is valid")
});
const TEMPLATE_WORDS: [&str; 5] = ["end", "else", "break", "continue", "nil"];

/// A command or a message for coding agents that the user has kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snippet {
    pub name: String,
    pub text: String,
    /// Whether it is for a coding agent, and not for the prompt.
    pub is_message: bool,
}

/// Something to fill in before a snippet is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blank {
    pub name: String,
    /// What it starts from. An empty one means that nothing has to be filled in.
    pub value: Option<String>,
}

impl Snippet {
    /// What has to be filled in, each name once.
    pub fn blanks(&self) -> Vec<Blank> {
        let mut blanks: Vec<Blank> = Vec::new();
        for found in BLANK.captures_iter(&self.text).filter(is_blank) {
            let value = found.get(3).map(|value| value.as_str().trim().to_string());
            match blanks.iter_mut().find(|blank| blank.name == found[2]) {
                Some(known) => known.value = known.value.take().or(value),
                None => blanks.push(Blank { name: found[2].into(), value }),
            }
        }
        blanks
    }

    /// The text with the values of the blanks, in the order of `blanks`.
    pub fn filled(&self, values: &[String]) -> String {
        let blanks = self.blanks();
        let fill = |found: &Captures| {
            let place = blanks.iter().position(|blank| is_blank(found) && blank.name == found[2]);
            place.and_then(|place| values.get(place)).map_or_else(|| found[0].to_string(), Clone::clone)
        };
        BLANK.replace_all(&self.text, fill).into_owned()
    }

    /// Says what is wrong with it.
    pub fn problem(&self) -> Option<&'static str> {
        if self.name.is_empty() {
            Some("Give it a name.")
        } else if self.text.is_empty() {
            Some("Enter a command or a message.")
        } else if !self.is_message && self.text.contains('\n') {
            // Each line could run on its own.
            Some("A command has to be on one line. Join several with &&.")
        } else {
            None
        }
    }
}

fn is_blank(found: &Captures) -> bool {
    found[1].is_empty() && !TEMPLATE_WORDS.contains(&&found[2])
}
