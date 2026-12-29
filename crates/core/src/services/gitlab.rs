use std::sync::atomic::AtomicBool;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::services::ci_log::{Log, clean, name};
use crate::services::github::{is_web, parse};
use crate::services::pipeline::{
    Check, CheckState, Comment, LogPlace, Pipeline, Place, Request, RequestState, Review, Service, is_logged_out,
    problem, question,
};
use crate::services::plain_text::{cut, percent_encoded};
use crate::services::shell_integration::quoted;
use crate::services::user_tool::{Failure, Problem, message};

const LONGEST_COMMENT: usize = 8000;
/// The most that GitLab gives out at once.
const PAGE: usize = 100;
const MAX_RERUNS: usize = 5;

#[derive(Deserialize)]
struct MergeRequest {
    iid: u64,
    title: String,
    state: String,
    #[serde(default)]
    draft: bool,
    web_url: String,
    target_branch: String,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
    #[serde(default)]
    has_conflicts: bool,
    /// The last commit.
    sha: Option<String>,
    detailed_merge_status: Option<String>,
    /// Only there if this one was asked for.
    head_pipeline: Option<FoundPipeline>,
}

#[derive(Deserialize)]
struct FoundPipeline {
    id: u64,
    /// The one of the fork, if it was started there.
    project_id: Option<u64>,
    #[serde(default)]
    status: String,
    web_url: Option<String>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    name: String,
    #[serde(default)]
    stage: String,
    status: String,
    failure_reason: Option<String>,
    #[serde(default)]
    allow_failure: bool,
    web_url: Option<String>,
}

#[derive(Deserialize)]
struct Discussion {
    notes: Vec<Note>,
}

#[derive(Deserialize)]
struct Note {
    body: String,
    author: Option<Author>,
    #[serde(default)]
    resolvable: bool,
    #[serde(default)]
    resolved: bool,
    position: Option<Position>,
}

#[derive(Deserialize)]
struct Author {
    username: String,
}

#[derive(Deserialize)]
struct Position {
    new_path: Option<String>,
    old_path: Option<String>,
    new_line: Option<u64>,
    old_line: Option<u64>,
}

/// Uses the documented interface of GitLab through `glab api`, because that changes less than the output of `glab`.
pub(crate) fn look_up(place: &Place) -> Result<Pipeline, Problem> {
    let explain = |failure| problem(failure, "glab", place.host());
    let mut pipeline = Pipeline {
        service: Service::GitLab,
        branch: name(&place.branch),
        is_default_branch: place.is_default_branch,
        request: None,
        checks: Vec::new(),
        comments: Vec::new(),
        notes: Vec::new(),
        rerun_command: None,
    };
    let branch = percent_encoded(&place.branch);
    let found: Vec<MergeRequest> =
        ask(place, &format!("merge_requests?source_branch={branch}&order_by=updated_at&per_page=20"))
            .map_err(explain)?;
    let is_open = |request: &&MergeRequest| request.state == "opened";
    // Somebody else’s fork can have a branch of the same name.
    let found: Vec<_> = found.into_iter().filter(|request| is_from_here(request, place)).collect();
    let chosen = found.iter().find(is_open).or(found.first()).map(|request| request.iid);
    let latest = match chosen {
        Some(number) => {
            let mut found: MergeRequest = ask(place, &format!("merge_requests/{number}")).map_err(explain)?;
            add_comments(&mut pipeline, number, place);
            let latest = found.head_pipeline.take();
            if !is_web(&found.web_url) {
                return Err(Problem::new(
                    "glab gave an answer that couldn’t be understood",
                    "Its address is wrong.",
                    None,
                ));
            }
            pipeline.request = Some(request(found));
            latest
        }
        None => {
            pipeline.notes.extend(place.remotes_note());
            let found: Vec<FoundPipeline> =
                ask(place, &format!("pipelines?ref={branch}&per_page=1")).map_err(explain)?;
            found.into_iter().next()
        }
    };
    if let Some(latest) = latest {
        let project = latest.project_id.map_or_else(|| ":fullpath".into(), |project| project.to_string());
        let address = format!("projects/{project}/pipelines/{}/jobs?per_page={PAGE}", latest.id);
        let jobs: Vec<Job> = match ask_at(place, &address) {
            Ok(jobs) => jobs,
            // The rest is still worth showing.
            Err(failure) => {
                pipeline.notes.push(format!("The jobs couldn’t be read. {}", explain(failure).detail));
                pipeline.checks.push(whole(latest));
                return Ok(pipeline);
            }
        };
        // Those that start another pipeline and wait for it are listed on their own.
        let triggers = ask_at::<Vec<Job>>(place, &format!("projects/{project}/pipelines/{}/bridges", latest.id));
        let is_whole_list = triggers.is_ok() && jobs.len() < PAGE;
        let triggers = triggers.unwrap_or_else(|failure| {
            pipeline
                .notes
                .push(format!("Other pipelines that this one starts couldn’t be read. {}", explain(failure).detail));
            Vec::new()
        });
        if jobs.len() == PAGE {
            pipeline.notes.push(format!("Only the last {PAGE} jobs are shown."));
        }
        // The jobs of a fork are only known there.
        let retry = |job: u64| match pipeline.request.as_ref().is_some_and(|request| request.is_from_fork) {
            true => format!("glab api --method POST projects/{project}/jobs/{job}/retry"),
            false => format!("glab ci retry {job}"),
        };
        let failed = jobs.iter().filter(|job| job.status == "failed" && !job.allow_failure);
        let commands: Vec<_> = failed.take(MAX_RERUNS).map(|job| retry(job.id)).collect();
        pipeline.rerun_command = (!commands.is_empty()).then(|| commands.join(" && "));
        pipeline.checks = jobs.into_iter().map(|job| check(job, &project)).collect();
        // They have no log themselves.
        pipeline.checks.extend(triggers.into_iter().map(|job| Check { log: None, ..check(job, &project) }));
        // One that can’t even start has no jobs.
        if latest.status == "failed" && pipeline.checks.iter().all(|check| check.state != CheckState::Failed) {
            let why = if is_whole_list { ", but none of its jobs did. .gitlab-ci.yml may have a mistake." } else { "" };
            let detail = format!("Failed{why}");
            pipeline.checks.push(Check { detail, ..whole(latest) });
        }
        pipeline.checks.sort_by_key(|check| check.state);
    }
    Ok(pipeline)
}

/// A pipeline as if it were one job. It has no log itself.
fn whole(pipeline: FoundPipeline) -> Check {
    let job = Job {
        id: pipeline.id,
        name: "Pipeline".into(),
        stage: String::new(),
        status: pipeline.status,
        failure_reason: None,
        allow_failure: false,
        web_url: pipeline.web_url,
    };
    Check { log: None, ..check(job, "") }
}

/// Whether a request is about the branch that is checked out: it comes from the project itself, or the last commit of
/// the fork is here too.
fn is_from_here(request: &MergeRequest, place: &Place) -> bool {
    if request.source_project_id == request.target_project_id {
        return true;
    }
    let Some(sha) = &request.sha else { return false };
    let is_commit = sha.len() >= 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit());
    let script = format!("\"$tool\" merge-base --is-ancestor {sha} HEAD");
    is_commit && question(place.folder, &["git"], &script, place.is_cancelled).ask(|_| false).is_ok()
}

fn request(found: MergeRequest) -> Request {
    let status = found.detailed_merge_status.as_deref();
    Request {
        number: found.iid,
        title: name(&found.title),
        url: found.web_url,
        state: match &*found.state {
            "merged" => RequestState::Merged,
            "closed" => RequestState::Closed,
            _ if found.draft => RequestState::Draft,
            _ => RequestState::Open,
        },
        review: match status {
            Some("not_approved") => Some(Review::Required),
            Some("requested_changes") => Some(Review::ChangesRequested),
            _ => None,
        },
        has_conflicts: found.has_conflicts,
        base: name(&found.target_branch),
        is_from_fork: found.source_project_id != found.target_project_id,
    }
}

fn check(job: Job, project: &str) -> Check {
    let (state, words) = match &*job.status {
        "success" => (CheckState::Passed, "Passed"),
        "failed" if job.allow_failure => (CheckState::Skipped, "Failed, which is allowed"),
        "failed" => (CheckState::Failed, "Failed"),
        "canceled" | "canceling" => (CheckState::Cancelled, "Cancelled"),
        "skipped" => (CheckState::Skipped, "Skipped"),
        // Nothing happens until somebody starts it, so there is nothing to wait for.
        "manual" => (CheckState::Skipped, "Has to be started by hand"),
        "scheduled" => (CheckState::Skipped, "Starts later"),
        "running" => (CheckState::Pending, "Running"),
        _ => (CheckState::Pending, "Waiting"),
    };
    let reason = job.failure_reason.filter(|reason| state == CheckState::Failed && reason != "script_failure");
    Check {
        name: name(&job.name),
        group: name(&job.stage),
        state,
        detail: reason.map_or_else(|| words.into(), |reason| format!("{words}: {}", name(&reason.replace('_', " ")))),
        url: job.web_url.filter(|url| is_web(url)),
        log: (job.status == "failed").then(|| LogPlace::GitLabJob { project: project.into(), job: job.id }),
    }
}

fn add_comments(pipeline: &mut Pipeline, number: u64, place: &Place) {
    let found = ask::<Vec<Discussion>>(place, &format!("merge_requests/{number}/discussions?per_page={PAGE}"));
    let discussions = match found {
        Ok(discussions) => discussions,
        // The rest is still worth showing.
        Err(failure) => {
            let reason = problem(failure, "glab", place.host()).detail;
            return pipeline.notes.push(format!("The review comments couldn’t be read. {reason}"));
        }
    };
    if discussions.len() == PAGE {
        pipeline.notes.push(format!("Only the first {PAGE} review comments were looked at."));
    }
    for discussion in discussions {
        if !discussion.notes.iter().any(|note| note.resolvable && !note.resolved) {
            continue;
        }
        let position = discussion.notes.iter().find_map(|note| note.position.as_ref());
        let path = position.and_then(|position| position.new_path.as_ref().or(position.old_path.as_ref()));
        let texts = discussion.notes.iter().map(|note| {
            let author = note.author.as_ref().map_or("Somebody", |author| &author.username);
            format!("{}: {}", name(author), clean(&note.body))
        });
        pipeline.comments.push(Comment {
            path: path.map_or_else(|| "The whole merge request".into(), |path| name(path)),
            line: position.and_then(|position| position.new_line.or(position.old_line)),
            text: cut(&texts.collect::<Vec<_>>().join("\n\n"), LONGEST_COMMENT),
            is_outdated: false,
        });
    }
}

pub(crate) fn log(folder: &str, project: &str, job: u64, is_cancelled: &AtomicBool) -> Result<Log, String> {
    let script = format!("NO_COLOR=1 \"$tool\" api projects/{project}/jobs/{job}/trace");
    // GitLab itself stops at 100 MB unless it is set up otherwise.
    let script = format!("log=$({script} | tail -c 400000); [ -n \"$log\" ] || exit 1; printf '%s\\n' \"$log\"");
    let output = question(folder, &["glab"], &script, is_cancelled).ask(is_logged_out);
    match output {
        // A refusal is printed like an answer.
        Ok(output) if output.starts_with(b"{\"message\"") || output.starts_with(b"{\"error\"") => {
            Err(format!("GitLab gave no log. It said: {}", message(&String::from_utf8_lossy(&output))))
        }
        Ok(output) => Ok(Log::parse(&output, false)),
        Err(failure) => Err(problem(failure, "glab", "GitLab").detail),
    }
}

fn ask<T: DeserializeOwned>(place: &Place, path: &str) -> Result<T, Failure> {
    ask_at(place, &format!("projects/:fullpath/{path}"))
}

fn ask_at<T: DeserializeOwned>(place: &Place, address: &str) -> Result<T, Failure> {
    let script = format!("NO_COLOR=1 \"$tool\" api {}", quoted(address));
    let output = question(place.folder, &["glab"], &script, place.is_cancelled).ask(is_logged_out)?;
    parse(&output)
}
