use std::sync::LazyLock;

use regex::Regex;

use crate::models::file_item::file_name;
use crate::services::code_changes::{ChangeKind, ChangedFile, ChangedLine, LineKind};
use crate::services::infrastructure_hints;
use crate::services::migration_hints;
use crate::services::package_files::packages;
use crate::services::plain_text::one_line;
use crate::services::workflow_hints;

const SHOWN_NAMES: usize = 3;
const LONGEST_NAME: usize = 60;
/// More would be a question that nobody can answer well.
const ASKED_FILES: usize = 30;
const LONGEST_PATH: usize = 300;

static TEST_FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) (^|/)(tests?|__tests__|specs?)/ | (^|/)test_[^/]+\.py$ | [_.](test|spec)\.\w+$
        | (Tests?|Spec)\.(java|kt|cs|swift|scala|php)$",
    )
});
static TEST: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?x)^\s*( func\ Test\w*\( | \#\[(\w+::)?test\b | (async\ )?def\ test_ | (it|test)(\.\w+)*\(\s*["'`]
        | @(Parameterized)?Test\b | func\ test\w*\( | (it|specify)\ ["'] )"#,
    )
});
static TEST_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"\b(it|test|describe)(\.\w+)*\.each\b|\bparametrize\b|\bt\.Run\(|#\[(rstest|case|test_case)\b|@ParameterizedTest\b",
    )
});
static SKIPPED_TEST: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) \b(it|test|describe|context|suite)\.(skip|only|todo|fixme)\b | \bx(it|test|describe)\( | \bt\.Skip(f|Now)?\(
        | \bpytest\.(mark\.)?(skip|xfail) | @(unittest\.)?skip(If|Unless)?\b | \#\[ignore\b | @(Disabled|Ignore)\b | \bXCTSkip",
    )
});
static ASSERTION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x)^\s*(await\s+)?( expect\w*[(!] | assert\w*(\.\w+)*\s*[(!] | assert\s | require\.\w+\( | XCTAssert\w*\( | \#expect\(
        | self\.assert\w+\( | (\$this->|self::|static::)assert\w+\( | Assert(ions)?\.\w+\( | t\.(is|deepEqual|equal|true|truthy)\(
        | (is_expected|expect\ ?\{) )",
    )
});
/// These only say that there is something, and not what.
static LOOSE_ASSERTION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) \.(toBeTruthy|toBeDefined|toBeFalsy|toHaveBeenCalled|toBeCalled)\(\) | \.not\.(toBeNull|toBeUndefined|toThrow)\(\)
        | \b(assert)?(NotNull|NotNone|IsNotNone|NotNil|NotEmpty|isNotNull|isNotEmpty|isDefined)\(\S* | \bXCTAssertNotNil\(
        | \bt\.truthy\( | \bassert!\([^=<>]*\.(is_some|is_ok)\(\) | ^\s*assert\s+[\w.()\[\]]+(\s+is\s+not\s+None)?\s*(\#.*)?$
        | \.to(\ be_truthy|\ be_present|_not\ be_nil|\.exist|\.be\.ok)\b",
    )
});
static SILENCED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) \beslint-disable | @ts-(ignore|nocheck|expect-error)\b | \#\s*noqa\b | \#\s*type:\s*ignore\b
        | \b(pylint|rubocop|swiftlint):\s*disable | //\s*nolint\b | \#!?\[allow\( | @SuppressWarnings\b
        | \bshellcheck\ disable= | \#\s*nosec\b | \b(tfsec|trivy):ignore: | \bcheckov:skip= | \bbiome-ignore\b",
    )
});
static CI_FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^\.github/(workflows|actions)/|^\.gitlab-ci\.yml$|^\.circleci/|(^|/)(Jenkinsfile|azure-pipelines\.yml)$")
});
/// Where coding agents look up what they are allowed to do, and what they run or connect to by themselves.
static AGENT_FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) (^|/)( \.claude/(settings(\.local)?\.json|hooks/.+) | \.mcp\.json | \.codex/(config\.toml|hooks\.json|rules/.+)
        | \.(gemini|qwen)/settings\.json | opencode\.jsonc? | \.opencode/(opencode\.jsonc?|plugins?/.+)
        | \.cursor/(hooks|mcp|cli)\.json | \.vscode/mcp\.json | \.github/(hooks/.+|mcp\.json|copilot/settings(\.local)?\.json) )$",
    )
});
/// These run commands when somebody opens the folder or commits.
static RUNS_ITSELF: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?x) (^|/)( \.envrc | \.husky/[^_][^/]* | \.githooks/.+ | \.pre-commit-config\.yaml | \.?lefthook\.ya?ml
        | \.vscode/tasks\.json | \.devcontainer/(.+/)?devcontainer\.json | \.devcontainer\.json )$",
    )
});
static IGNORED_FAILURE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\b(continue-on-error|allow_failure):\s*true\b|\|\|\s*true\b"));

pub(super) fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the built-in pattern is valid")
}

/// What to look at twice, because it is easily missed and agents do it to get done: tests that are gone or skipped,
/// warnings that are silenced, servers that are opened up, agents that get more freedom, and packages that nobody asked
/// for. Such things can be right, so they are only named.
pub(super) fn hints(file: &ChangedFile) -> Vec<String> {
    let name = file_name(&file.path);
    // Texts talk about these things without doing them.
    if [".md", ".mdx", ".rst", ".txt"].iter().any(|end| name.ends_with(end)) && !name.starts_with("requirements") {
        return Vec::new();
    }
    let lines = |kind| file.lines.iter().filter(move |line| line.kind == kind).map(|line| line.text.as_str());
    let more = |pattern: &Regex| gained(file, |_, text| pattern.is_match(text));
    let is_test = TEST_FILE.is_match(&file.path);
    let mut hints = Vec::new();
    if is_test && file.kind == ChangeKind::Deleted {
        let had_tests = lines(LineKind::Removed).any(|line| TEST.is_match(line));
        return had_tests.then(|| "Tests deleted".into()).into_iter().collect();
    }
    // Rust has its tests beside the code.
    if is_test || name.ends_with(".rs") {
        let loose = |text: &str| ASSERTION.is_match(text) && LOOSE_ASSERTION.is_match(text);
        // What it asserts may only come in the next lines.
        let is_open = |text: &str| {
            ["expect(", "assertThat(", "assert(", "assert!("].iter().any(|end| text.trim_end().ends_with(end))
        };
        let exact = |text: &str| ASSERTION.is_match(text) && !LOOSE_ASSERTION.is_match(text) && !is_open(text);
        let lost = -gained(file, |_, text| exact(text));
        // Only a part of a long change is known.
        let loosened = if file.is_cut { 0 } else { lost.min(gained(file, |_, text| loose(text))).max(0) };
        hints.extend(counted(loosened, "1 assertion says less", "assertions say less"));
        // One with a table can stand for several.
        if !lines(LineKind::Added).any(|line| TEST_TABLE.is_match(line)) {
            let fewer = -more(&TEST);
            hints.extend(counted(fewer, "1 test fewer", "tests fewer"));
            // They go with their test.
            if fewer <= 0 && !file.is_cut {
                hints.extend(counted(-more(&ASSERTION), "1 assertion fewer", "assertions fewer"));
            }
        }
        hints.extend(counted(more(&SKIPPED_TEST), "1 test skipped", "tests skipped"));
    }
    hints.extend(counted(more(&SILENCED), "1 warning silenced", "warnings silenced"));
    if CI_FILE.is_match(&file.path) {
        let mut found = workflow_hints::hints(file);
        found.extend((more(&IGNORED_FAILURE) > 0).then(|| "CI goes on after a failure".into()));
        if found.is_empty() {
            found.push("Changes what CI does".into());
        }
        hints.extend(found);
    }
    if AGENT_FILE.is_match(&file.path) {
        hints.push("Changes what agents may do or run".into());
    }
    if RUNS_ITSELF.is_match(&file.path) {
        hints.push("Runs commands by itself".into());
    }
    hints.extend(infrastructure_hints::hints(file));
    hints.extend(migration_hints::hints(file));
    hints.extend(new_packages(name, &file.lines));
    hints
}

/// Asks an agent for the reasons of what is marked, or `None` if nothing is.
pub(super) fn question(files: &[ChangedFile]) -> Option<String> {
    let marked: Vec<_> = files.iter().filter(|file| !file.hints.is_empty()).collect();
    let mut lines: Vec<_> = marked
        .iter()
        .take(ASKED_FILES)
        .map(|file| format!("- {}: {}", one_line(&file.path, LONGEST_PATH), file.hints.join(". ")))
        .collect();
    if marked.len() > ASKED_FILES {
        lines.push(format!("- and {} more files", marked.len() - ASKED_FILES));
    }
    (!lines.is_empty()).then(|| {
        format!(
            "These changes need a closer look:\n\n{}\n\nFor each, tell me why it is needed and what else would work. \
             Don’t change anything yet.\n",
            lines.join("\n")
        )
    })
}

/// How many more lines fit than before, given their place and text. Lines that were only moved don’t count.
pub(super) fn gained(file: &ChangedFile, fits: impl Fn(usize, &str) -> bool) -> isize {
    let fitting = file.lines.iter().enumerate().filter(|(place, line)| fits(*place, &line.text));
    fitting.fold(0, |count, (_, line)| match line.kind {
        LineKind::Added => count + 1,
        LineKind::Removed => count - 1,
        _ => count,
    })
}

fn counted(count: isize, one: &str, many: &str) -> Option<String> {
    match count {
        ..=0 => None,
        1 => Some(one.into()),
        count => Some(format!("{count} {many}")),
    }
}

/// Agents can make up the names of packages, and somebody else may have taken such a name.
fn new_packages(file: &str, lines: &[ChangedLine]) -> Option<String> {
    // A new version of a package is no new package.
    let before = packages(file, lines, LineKind::Removed);
    let mut names: Vec<String> = Vec::new();
    for name in packages(file, lines, LineKind::Added) {
        if !before.contains(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    let shown: Vec<_> = names.iter().take(SHOWN_NAMES).map(|name| one_line(name, LONGEST_NAME)).collect();
    match names.len() {
        0 => None,
        1 => Some(format!("New package {}", shown[0])),
        count if count > SHOWN_NAMES => Some(format!("{count} new packages: {}…", shown.join(", "))),
        _ => Some(format!("New packages {}", shown.join(", "))),
    }
}
