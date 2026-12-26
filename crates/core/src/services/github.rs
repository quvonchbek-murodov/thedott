use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;

use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::services::ci_log::{Log, clean, name};
use crate::services::pipeline::{
    Check, CheckState, Comment, LogPlace, Pipeline, Place, Request, RequestState, Review, Service, is_logged_out,
    problem, question,
};
use crate::services::plain_text::cut;
use crate::services::shell_integration::quoted;
use crate::services::user_tool::{Failure, Problem, message};

const MAX_CHECKS: usize = 300;
const MAX_RERUNS: usize = 5;
const LONGEST_COMMENT: usize = 8000;
/// A question from this app can’t be answered, and hints about updates would be taken for errors.
pub(crate) const QUIET: &str =
    "export GH_PROMPT_DISABLED=1 GH_NO_UPDATE_NOTIFIER=1 NO_COLOR=1; unset GH_DEBUG CLICOLOR_FORCE\n";

const THREADS: &str = "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { \
     pullRequest(number: $number) { reviewThreads(first: 100) { pageInfo { hasNextPage } nodes { isResolved isOutdated \
     path line originalLine comments(first: 20) { nodes { author { login } body } } } } } } }";

pub(crate) static PULL_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://([\w.-]+)/([\w.-]+)/([\w.-]+)/pull/\d+$").expect("the built-in pattern is valid")
});
static RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://([\w.-]+/[\w.-]+/[\w.-]+)/actions/runs/(\d+)(?:/attempts/\d+)?(?:/jobs?/(\d+))?")
        .expect("the built-in pattern is valid")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    number: u64,
    title: String,
    state: String,
    is_draft: bool,
    url: String,
    review_decision: Option<String>,
    base_ref_name: String,
    is_cross_repository: bool,
    mergeable: Option<String>,
}

#[derive(Deserialize)]
struct FoundCheck {
    name: String,
    state: String,
    link: Option<String>,
    workflow: Option<String>,
    event: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    workflow_name: Option<String>,
    display_title: Option<String>,
    status: String,
    conclusion: Option<String>,
    event: Option<String>,
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Threads {
    page_info: PageInfo,
    nodes: Vec<Thread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
    is_outdated: bool,
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    comments: Notes,
}

#[derive(Deserialize)]
struct Notes {
    nodes: Vec<Note>,
}

#[derive(Deserialize)]
struct Note {
    /// Missing if the account was deleted.
    author: Option<Author>,
    body: String,
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

pub(crate) fn look_up(place: &Place) -> Result<Pipeline, Problem> {
    let mut pipeline = Pipeline {
        service: Service::GitHub,
        branch: name(&place.branch),
        is_default_branch: place.is_default_branch,
        request: None,
        checks: Vec::new(),
        comments: Vec::new(),
        notes: Vec::new(),
        rerun_command: None,
    };
    let explain = |failure| problem(failure, "gh", place.host());
    let fields = "number,title,state,isDraft,url,reviewDecision,baseRefName,isCrossRepository,mergeable";
    let found = ask::<PullRequest>(place.folder, &format!("pr view --json {fields}"), place.is_cancelled);
    match found {
        Ok(found) => {
            // The address is used in commands and opened in the browser.
            if !PULL_REQUEST.is_match(&found.url) {
                return Err(Problem::new(
                    "gh gave an answer that couldn’t be understood",
                    "Its address is wrong.",
                    None,
                ));
            }
            add_checks(&mut pipeline, &found.url, place).map_err(explain)?;
            add_comments(&mut pipeline, &found, place);
            pipeline.request = Some(request(found));
        }
        Err(Failure::Said { text, .. }) if text.contains("no pull requests found") => {
            pipeline.notes.extend(place.remotes_note());
            add_runs(&mut pipeline, place).map_err(explain)?;
        }
        Err(failure) => return Err(explain(failure)),
    }
    pipeline.checks.sort_by_key(|check| check.state);
    pipeline.rerun_command = rerun_command(&pipeline.checks, place.remotes.len() > 1);
    Ok(pipeline)
}

fn request(found: PullRequest) -> Request {
    let state = match &*found.state {
        "MERGED" => RequestState::Merged,
        "CLOSED" => RequestState::Closed,
        _ if found.is_draft => RequestState::Draft,
        _ => RequestState::Open,
    };
    let review = match found.review_decision.as_deref() {
        Some("APPROVED") => Some(Review::Approved),
        Some("CHANGES_REQUESTED") => Some(Review::ChangesRequested),
        Some("REVIEW_REQUIRED") => Some(Review::Required),
        // Empty if nobody has to review it.
        _ => None,
    };
    Request {
        number: found.number,
        title: name(&found.title),
        url: found.url,
        state,
        review,
        has_conflicts: found.mergeable.as_deref() == Some("CONFLICTING"),
        base: name(&found.base_ref_name),
        is_from_fork: found.is_cross_repository,
    }
}

fn add_checks(pipeline: &mut Pipeline, url: &str, place: &Place) -> Result<(), Failure> {
    let arguments = format!("pr checks {} --json name,state,link,workflow,event,description", quoted(url));
    let found = match ask::<Vec<FoundCheck>>(place.folder, &arguments, place.is_cancelled) {
        // Nothing checks this branch, or not yet.
        Err(Failure::Said { text, .. }) if text.contains("no checks reported") => return Ok(()),
        found => found?,
    };
    if found.len() > MAX_CHECKS {
        pipeline.notes.push(format!("Only {MAX_CHECKS} of {} checks are shown.", found.len()));
    }
    let mut checks: Vec<_> = found.into_iter().map(|found| check(found, url)).collect();
    checks.sort_by_key(|check| check.state);
    checks.truncate(MAX_CHECKS);
    pipeline.checks = checks;
    Ok(())
}

/// The name of the computer in an address.
fn host(url: &str) -> Option<&str> {
    url.strip_prefix("https://")?.split('/').next()
}

/// `trusted` is an address that `gh` itself gave. Anybody who may set a check can link it to anywhere, and `gh` would log
/// in there.
fn check(found: FoundCheck, trusted: &str) -> Check {
    let (state, words) = state(&found.state);
    let description = found.description.map(|text| name(&text)).filter(|text| !text.is_empty());
    let url = found.link.filter(|link| is_web(link));
    let log = url.as_deref().filter(|_| state == CheckState::Failed).and_then(|link| {
        let run = RUN.captures(link).filter(|_| host(link) == host(trusted))?;
        let repository = run[1].to_string();
        Some(match run.get(3).and_then(|job| job.as_str().parse().ok()) {
            Some(job) => LogPlace::GitHubJob { repository, job },
            None => LogPlace::GitHubRun { repository, run: run[2].parse().ok()? },
        })
    });
    let event = found.event.filter(|event| !event.is_empty()).map(|event| format!(" ({})", name(&event)));
    let workflow = found.workflow.map(|workflow| name(&workflow)).unwrap_or_default();
    Check {
        name: name(&found.name),
        group: if workflow.is_empty() { workflow } else { workflow + &event.unwrap_or_default() },
        state,
        detail: description.unwrap_or_else(|| words.into()),
        url,
        log,
    }
}

/// `gh` itself counts states that it doesn’t know as pending, also those that never change again.
fn state(state: &str) -> (CheckState, &'static str) {
    match state.to_uppercase().as_str() {
        "SUCCESS" => (CheckState::Passed, "Passed"),
        "FAILURE" | "ERROR" => (CheckState::Failed, "Failed"),
        "TIMED_OUT" => (CheckState::Failed, "Took too long"),
        "STARTUP_FAILURE" => (CheckState::Failed, "Couldn’t start"),
        "ACTION_REQUIRED" => (CheckState::Failed, "Needs somebody to allow it"),
        "CANCELLED" => (CheckState::Cancelled, "Cancelled"),
        "STALE" => (CheckState::Cancelled, "Given up"),
        "SKIPPED" => (CheckState::Skipped, "Skipped"),
        "NEUTRAL" => (CheckState::Skipped, "Neutral"),
        "IN_PROGRESS" => (CheckState::Pending, "Running"),
        "WAITING" => (CheckState::Pending, "Waits for an approval"),
        _ => (CheckState::Pending, "Waiting"),
    }
}

/// The last run of each workflow for the branch.
fn add_runs(pipeline: &mut Pipeline, place: &Place) -> Result<(), Failure> {
    let fields = "workflowName,displayTitle,status,conclusion,event,url";
    let arguments = format!("run list --branch {} --limit 30 --json {fields}", quoted(&place.branch));
    let mut seen = HashSet::new();
    for run in ask::<Vec<Run>>(place.folder, &arguments, place.is_cancelled)? {
        // The latest comes first.
        if !seen.insert((run.workflow_name.clone(), run.event.clone())) {
            continue;
        }
        let conclusion = run.conclusion.filter(|conclusion| !conclusion.is_empty());
        let title = run.display_title.unwrap_or_default();
        let is_named = run.workflow_name.as_ref().is_some_and(|name| !name.is_empty());
        let url = run.url.clone();
        pipeline.checks.push(check(
            FoundCheck {
                name: run.workflow_name.filter(|_| is_named).unwrap_or_else(|| title.clone()),
                state: conclusion.unwrap_or(run.status),
                link: Some(run.url),
                workflow: is_named.then_some(title),
                event: run.event,
                description: None,
            },
            &url,
        ));
    }
    Ok(())
}

fn add_comments(pipeline: &mut Pipeline, request: &PullRequest, place: &Place) {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Found {
        review_threads: Threads,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Repository {
        pull_request: Found,
    }
    #[derive(Deserialize)]
    struct Data {
        repository: Repository,
    }
    #[derive(Deserialize)]
    struct Answer {
        data: Data,
    }
    let Some(parts) = PULL_REQUEST.captures(&request.url) else { return };
    let arguments = format!(
        "api graphql --hostname {} -f owner={} -f name={} -F number={} -f query={}",
        quoted(&parts[1]),
        quoted(&parts[2]),
        quoted(&parts[3]),
        request.number,
        quoted(THREADS)
    );
    let threads = match ask::<Answer>(place.folder, &arguments, place.is_cancelled) {
        Ok(answer) => answer.data.repository.pull_request.review_threads,
        // The rest is still worth showing.
        Err(failure) => {
            let reason = problem(failure, "gh", &parts[1]).detail;
            return pipeline.notes.push(format!("The review comments couldn’t be read. {reason}"));
        }
    };
    if threads.page_info.has_next_page {
        pipeline.notes.push("Only the first 100 review comments were looked at.".into());
    }
    let open = threads.nodes.into_iter().filter(|thread| !thread.is_resolved);
    pipeline.comments.extend(open.map(|thread| {
        let texts = thread.comments.nodes.iter().map(|note| {
            let author = note.author.as_ref().map_or("Somebody", |author| &author.login);
            format!("{}: {}", name(author), clean(&note.body))
        });
        Comment {
            path: name(&thread.path),
            line: thread.line.or(thread.original_line),
            text: cut(&texts.collect::<Vec<_>>().join("\n\n"), LONGEST_COMMENT),
            is_outdated: thread.is_outdated,
        }
    }));
}

fn rerun_command(checks: &[Check], names_repository: bool) -> Option<String> {
    let mut commands: Vec<String> = Vec::new();
    // Only those of GitHub itself have a log here.
    for check in checks.iter().filter(|check| check.log.is_some()) {
        let Some(run) = check.url.as_deref().and_then(|url| RUN.captures(url)) else { continue };
        let repository = if names_repository { format!(" --repo {}", &run[1]) } else { String::new() };
        let command = format!("gh run rerun {} --failed{repository}", &run[2]);
        if !commands.contains(&command) && commands.len() < MAX_RERUNS {
            commands.push(command);
        }
    }
    (!commands.is_empty()).then(|| commands.join(" && "))
}

pub(crate) fn log(folder: &str, place: &LogPlace, is_cancelled: &AtomicBool) -> Result<Log, String> {
    // A log can have hundreds of megabytes. The first step that failed is most likely the reason for the others.
    const END: &str =
        "| LC_ALL=C awk -F '\\t' 'NR == 1 { job = $1; step = $2 } $1 == job && $2 == step' | tail -c 400000";
    let (repository, script) = match place {
        LogPlace::GitHubJob { repository, job } => {
            (repository, format!("run view --job {job} --log-failed --repo {} {END}", quoted(repository)))
        }
        LogPlace::GitHubRun { repository, run } => {
            (repository, format!("run view {run} --log-failed --repo {} {END}", quoted(repository)))
        }
        LogPlace::GitLabJob { .. } => return Err("This job isn’t on GitHub.".into()),
    };
    let host = repository.split('/').next().unwrap_or_default();
    let said = match run(folder, &script, is_cancelled) {
        Ok((output, _)) if !output.is_empty() => return Ok(Log::parse(&output, true)),
        // The end of the pipe has succeeded anyway.
        Ok((_, said)) => said,
        Err(failure) => return Err(problem(failure, "gh", host).detail),
    };
    let is_running = said.contains("still in progress");
    // As long as other jobs are running, only this gives out the log of one that has ended.
    if let LogPlace::GitHubJob { job, .. } = place
        && let Some((_, path)) = repository.split_once('/')
        && (is_running || said.contains("log not found") || said.is_empty())
    {
        let address = quoted(&format!("repos/{path}/actions/jobs/{job}/logs"));
        let script = format!("api --hostname {} {address} | tail -c 400000", quoted(host));
        // A refusal is printed like an answer.
        if let Ok((output, said)) = run(folder, &script, is_cancelled)
            && said.is_empty()
            && !output.is_empty()
        {
            return Ok(Log::parse(&output, false));
        }
    }
    Err(match () {
        () if is_running => "GitHub gives out the log when the whole run has ended. Try again then.".into(),
        () if said.is_empty() || said.contains("log not found") => {
            "There is no log. It may have been deleted, or the job never started.".into()
        }
        () => problem(Failure::Said { code: 1, text: said }, "gh", host).detail,
    })
}

/// Returns what `gh` prints, and what it says about errors.
fn run(folder: &str, arguments: &str, is_cancelled: &AtomicBool) -> Result<(Vec<u8>, String), Failure> {
    // Behind a pipe a failure doesn’t show, so what was said goes to the end.
    let script = format!(
        "{QUIET}{{ said=$({{ \"$tool\" {arguments}; }} 2>&1 1>&4 4>&-); }} 4>&1\nprintf '\\002%s' \"$said\" | head -c 16000"
    );
    let mut output = question(folder, &["gh"], &script, is_cancelled).ask(|_| false)?;
    let end = output.iter().rposition(|byte| *byte == 2).unwrap_or(output.len());
    let said = String::from_utf8_lossy(output.get(end + 1..).unwrap_or_default()).into_owned();
    output.truncate(end);
    Ok((output, said))
}

fn ask<T: DeserializeOwned>(folder: &str, arguments: &str, is_cancelled: &AtomicBool) -> Result<T, Failure> {
    let output =
        question(folder, &["gh"], &format!("{QUIET}\"$tool\" {arguments}"), is_cancelled).ask(is_logged_out)?;
    parse(&output)
}

pub(crate) fn parse<T: DeserializeOwned>(output: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(output).map_err(|error| Failure::Said {
        code: 1,
        text: message(&format!("The answer couldn’t be understood: {error}")),
    })
}

pub(crate) fn is_web(url: &str) -> bool {
    url.starts_with("https://") && !url.contains(|c: char| c.is_control() || c.is_whitespace())
}
