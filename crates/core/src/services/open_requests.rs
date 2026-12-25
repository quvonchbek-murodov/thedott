use std::cmp::Reverse;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::Value;

use crate::services::ci_log::{name, without_codes};
use crate::services::github::{PULL_REQUEST, QUIET, parse};
use crate::services::pipeline::{is_logged_out, problem, question};
use crate::services::shell_integration::quoted;
use crate::services::user_tool::{Problem, message};
use crate::services::{app_paths, timestamp};

/// Both lists in one question, each as long as GitHub allows. The state of the checks is asked through the last commit,
/// as `gh` does it, because an older GitHub Enterprise knows no other way.
const QUERY: &str = "query { \
     mine: search(query: \"is:pr is:open archived:false author:@me sort:updated-desc\", type: ISSUE, first: 100) { ...Found } \
     asked: search(query: \"is:pr is:open archived:false review-requested:@me sort:updated-desc\", type: ISSUE, first: 100) { ...Found } } \
     fragment Found on SearchResultItemConnection { issueCount nodes { ... on PullRequest { \
     number title url isDraft updatedAt reviewDecision mergeable mergeStateStatus isInMergeQueue author { login } \
     repository { viewerPermission } commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } } } }";

/// Many times what 200 pull requests need.
const LONGEST_ANSWER: usize = 2_000_000;

/// What an open pull request needs next, in the order in which the user should look at them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    FailedChecks,
    RequestedChanges,
    Conflict,
    /// Somebody else’s, which the user is asked to review.
    OwnReview,
    Merge,
    /// The base branch has to be merged into it first.
    Update,
    /// A rule of the repository forbids merging, and GitHub doesn’t say which.
    Unblocking,
    RunningChecks,
    Queue,
    Review,
    /// The user may not merge it.
    Maintainer,
    /// GitHub works out whether something can be merged only when it is asked.
    Unknown,
    Draft,
}

impl Need {
    fn words(self) -> &'static str {
        match self {
            Self::FailedChecks => "Checks failed",
            Self::RequestedChanges => "Changes requested",
            Self::Conflict => "Merge conflict",
            Self::OwnReview => "Your review is requested",
            Self::Merge => "Ready to merge",
            Self::Update => "Behind its base branch",
            Self::Unblocking => "Merging is blocked",
            Self::RunningChecks => "Checks are running",
            Self::Queue => "In the merge queue",
            Self::Review => "Waiting for a review",
            Self::Maintainer => "Waiting for a maintainer",
            Self::Unknown => "GitHub doesn’t know yet if it can be merged",
            Self::Draft => "Draft",
        }
    }
}

/// An open pull request in any repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRequest {
    pub title: String,
    pub url: String,
    /// The owner and name.
    pub repository: String,
    pub number: u64,
    /// Who wrote it, unless it was the user.
    pub author: Option<String>,
    pub need: Need,
    /// The need in words, and what else is wrong.
    pub status: String,
    pub updated: SystemTime,
}

impl OpenRequest {
    pub fn checks_url(&self) -> String {
        format!("{}/checks", self.url)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenRequests {
    /// Those that need the user come first.
    pub requests: Vec<OpenRequest>,
    /// What is missing from the list, and why.
    pub notes: Vec<String>,
}

#[derive(Deserialize)]
struct Answer {
    data: Data,
    #[serde(default)]
    errors: Vec<Value>,
}

#[derive(Deserialize)]
struct Data {
    mine: Option<Found>,
    asked: Option<Found>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    issue_count: usize,
    /// Empty where GitHub refuses to tell more.
    nodes: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    updated_at: String,
    review_decision: Option<String>,
    mergeable: String,
    merge_state_status: String,
    is_in_merge_queue: bool,
    /// Missing if the account was deleted.
    author: Option<Author>,
    repository: Repository,
    commits: Value,
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    viewer_permission: Option<String>,
}

/// Asks GitHub for the open pull requests that the user wrote or is asked to review, in all repositories. Blocks until
/// done.
pub fn look_up(is_cancelled: &AtomicBool) -> Result<OpenRequests, Problem> {
    // One organization that wants another login makes `gh` fail, but the answer still has all others. The shell holds
    // it, so its size is limited, and how `gh` ended is its last line.
    let script = format!(
        "{QUIET}answer=$({{ \"$tool\" api graphql -f query={}; printf '\\n%s' \"$?\"; }} | head -c {LONGEST_ANSWER})\n\
         printf '%s\\n' \"$answer\" | sed '$d'\n\
         case $answer in *'\"nodes\":'*) return 0 ;; esac\n\
         return \"$(printf '%s' \"$answer\" | tail -c 4 | tail -n 1)\"",
        quoted(QUERY)
    );
    let home = app_paths::home();
    let output = question(&home.to_string_lossy(), &["gh"], &script, is_cancelled).ask(is_logged_out);
    let answer = output.and_then(|output| parse::<Answer>(&output));
    answer.map(read).map_err(|failure| problem(failure, "gh", "github.com"))
}

fn read(answer: Answer) -> OpenRequests {
    let mut found = OpenRequests::default();
    for (list, is_mine) in [(answer.data.mine, true), (answer.data.asked, false)] {
        let whose = if is_mine { "that you wrote" } else { "to review" };
        let Some(list) = list else {
            found.notes.push(format!("The pull requests {whose} couldn’t be read."));
            continue;
        };
        if list.issue_count > list.nodes.len() {
            let (shown, all) = (list.nodes.len(), list.issue_count);
            found.notes.push(format!("Only the latest {shown} of {all} pull requests {whose} are shown."));
        }
        for node in list.nodes {
            // One that can’t be understood must not hide the others.
            if let Some(request) = serde_json::from_value(node).ok().and_then(|node| request(node, is_mine))
                && !found.requests.iter().any(|known| known.url == request.url)
            {
                found.requests.push(request);
            }
        }
    }
    if let Some(error) = answer.errors.first() {
        let reason = error.get("message").and_then(Value::as_str).unwrap_or_default();
        found.notes.push(format!("Something may be missing. GitHub said: {}", message(&without_codes(reason))));
    }
    found.requests.sort_by_key(|request| (request.need, Reverse(request.updated)));
    found
}

fn request(found: PullRequest, is_mine: bool) -> Option<OpenRequest> {
    // The address is opened in the browser.
    let address = PULL_REQUEST.captures(&found.url)?;
    let repository = format!("{}/{}", &address[2], &address[3]);
    let updated = timestamp::system_time(timestamp::seconds(&found.updated_at)?.try_into().ok()?)?;
    let (need, status) = state(&found, is_mine);
    let author = found.author.map_or_else(|| "somebody".into(), |author| name(&author.login));
    Some(OpenRequest {
        title: name(&found.title),
        repository,
        number: found.number,
        author: (!is_mine).then_some(author),
        need,
        status,
        updated,
        url: found.url,
    })
}

fn state(found: &PullRequest, is_mine: bool) -> (Need, String) {
    let checks = found.commits.pointer("/nodes/0/commit/statusCheckRollup/state").and_then(Value::as_str);
    let review = found.review_decision.as_deref();
    let problems = [
        (Need::FailedChecks, matches!(checks, Some("FAILURE" | "ERROR"))),
        (Need::RequestedChanges, review == Some("CHANGES_REQUESTED")),
        (Need::Conflict, found.mergeable == "CONFLICTING"),
    ];
    let problems: Vec<_> = problems.into_iter().filter_map(|(need, is_there)| is_there.then_some(need)).collect();
    let may_merge = matches!(found.repository.viewer_permission.as_deref(), Some("ADMIN" | "MAINTAIN" | "WRITE"));
    let need = match &*found.merge_state_status {
        _ if found.is_draft => Need::Draft,
        _ if !is_mine => Need::OwnReview,
        _ if !problems.is_empty() => problems[0],
        _ if found.is_in_merge_queue => Need::Queue,
        _ if matches!(checks, Some("PENDING" | "EXPECTED")) => Need::RunningChecks,
        _ if review == Some("REVIEW_REQUIRED") => Need::Review,
        _ if !may_merge => Need::Maintainer,
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" => Need::Merge,
        "BEHIND" => Need::Update,
        "BLOCKED" => Need::Unblocking,
        _ => Need::Unknown,
    };
    let others = problems.iter().filter(|problem| **problem != need).map(|problem| problem.words().to_lowercase());
    (need, [need.words().to_string()].into_iter().chain(others).collect::<Vec<_>>().join(", "))
}
