use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::services::client_certificate::{self, ClientCertificate};
use crate::services::cluster::{Cluster, PodPage, namespaces};
use crate::services::cluster_checks;
use crate::services::cluster_problems::Severity;
use crate::services::gitops::{self, Extensions};
use crate::services::plain_text::{one_line, percent_encoded, without_disguises};
use crate::services::rollouts::Versions;
use crate::services::shell_integration::{go_to, quoted};
use crate::services::user_tool::FOLDERS;
use crate::services::{FileError, SshConnection, script};

/// For one answer. A page of pods is a few megabytes.
const LIMIT: usize = 48 * 1024 * 1024;
/// How many things are asked for at once, which is what `kubectl` does too.
const PAGE: usize = 500;
/// More pods than this are only counted, because the user waits for them and the cluster has to look them all up.
const MAX_PODS: usize = 2000;
/// No further pages are asked for after this long.
const PAGES_PATIENCE: Duration = Duration::from_secs(20);
/// For a look at everything. Logins in the kubeconfig can wait forever for somebody who isn’t there.
const PATIENCE: Duration = Duration::from_secs(30);
/// For what the overview can do without.
const EXTRAS_PATIENCE: Duration = Duration::from_secs(4);
/// How many pages of the versions of deployments are read. There are up to ten of each.
const VERSION_PAGES: usize = 6;
/// For what asks more than once.
const CHECKS_PATIENCE: Duration = Duration::from_secs(12);
/// For the kubeconfig alone, which needs neither a login nor the cluster.
const CONFIG_PATIENCE: Duration = Duration::from_secs(5);
/// Starts a part of what the script prints, and what follows the answer in it. JSON holds neither.
const PART: char = '\u{1}';
const STATUS: char = '\u{2}';
/// How `timeout` ends when it had to stop something.
const TIMED_OUT: &str = "124";
const ERROR_LENGTH: usize = 300;

const CONTEXTS: &str =
    r#"jsonpath={.current-context}{"\n"}{range .contexts[*]}{.name}{"\t"}{.context.namespace}{"\n"}{end}"#;

const FIND: &str = "command -v kubectl >/dev/null 2>&1 || { echo thedott-no-kubectl >&2; exit 1; }\n";

/// Asks for one thing after the other and stops if the cluster doesn’t answer. Without the right to see something, there
/// may still be more to see. On a server, only `timeout` can end a login that hangs.
const ASK: &str = r#"
wait=; command -v timeout >/dev/null 2>&1 && wait="timeout 20"
ask() {
  printf '\001%s\n' "$1"
  { said=$($wait kubectl --context="$CONTEXT" --request-timeout=10s get --raw "$2" 2>&1 >&3 3>&- </dev/null); status=$?; } 3>&1
  printf '\002%s\n%s' "$status" "$said"
  case $status:$said in 0:* | *orbidden* | *NotFound*) ;; *) exit 0 ;; esac
}
"#;

/// What decides in the user’s shell which cluster `kubectl` works with, and which settings others use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Environment {
    /// These are empty if they aren’t set, and `None` if the shell hasn’t told.
    pub kubeconfig: Option<String>,
    pub aws_profile: Option<String>,
    pub aws_default_profile: Option<String>,
    pub aws_config_file: Option<String>,
    /// Whether there is one. It counts more than a profile.
    pub has_aws_key: bool,
    /// These say which Docker to work with.
    pub docker_host: Option<String>,
    pub docker_context: Option<String>,
    /// Where these agents keep their settings, if not in the usual folder.
    pub claude_folder: Option<String>,
    pub codex_folder: Option<String>,
    pub path: Option<String>,
    /// Paths in the variables can start from here.
    pub directory: Option<String>,
}

impl Environment {
    /// Takes over what the shell reports.
    pub fn set(&mut self, name: &str, value: &str) {
        let variable = match name {
            "KUBECONFIG" => &mut self.kubeconfig,
            "AWS_PROFILE" => &mut self.aws_profile,
            "AWS_DEFAULT_PROFILE" => &mut self.aws_default_profile,
            "AWS_CONFIG_FILE" => &mut self.aws_config_file,
            "AWS_ACCESS_KEY_ID" => {
                self.has_aws_key = !value.is_empty();
                return;
            }
            "DOCKER_HOST" => &mut self.docker_host,
            "DOCKER_CONTEXT" => &mut self.docker_context,
            "CLAUDE_CONFIG_DIR" => &mut self.claude_folder,
            "CODEX_HOME" => &mut self.codex_folder,
            "PATH" => &mut self.path,
            _ => return,
        };
        *variable = Some(value.into());
    }

    /// Whether `kubectl` works with the same cluster here as in the shell.
    pub fn is_known(&self) -> bool {
        self.kubeconfig.is_some()
    }

    /// The files of the kubeconfig, or `None` for the usual one.
    pub fn config_files(&self) -> Option<impl Iterator<Item = &str>> {
        let files = self.kubeconfig.as_deref().filter(|files| !files.is_empty())?;
        Some(files.split(':').filter(|file| !file.is_empty()))
    }

    /// Whether the kubeconfig is another one in another folder.
    pub fn depends_on_directory(&self) -> bool {
        self.config_files().is_some_and(|mut files| files.any(|file| !file.starts_with('/')))
    }

    /// The file with the profiles of AWS on this Mac, or `None` if that depends on the folder.
    pub fn aws_config(&self, home: &Path) -> Option<PathBuf> {
        let file = self.aws_config_file.as_deref().filter(|file| !file.is_empty()).unwrap_or("~/.aws/config");
        let file = file.strip_prefix("~/").map_or_else(|| file.into(), |rest| home.join(rest));
        file.is_absolute().then_some(file)
    }

    pub fn has_same_docker(&self, other: &Self) -> bool {
        (&self.docker_host, &self.docker_context) == (&other.docker_host, &other.docker_context)
    }

    /// Whether the Docker of the shell is on another computer, as far as its address tells. The name of a context doesn’t.
    pub fn has_docker_elsewhere(&self) -> bool {
        let address = self.docker_host.as_deref().unwrap_or_default();
        let (kind, rest) = address.split_once("://").unwrap_or(("tcp", address));
        if !["tcp", "ssh", "http", "https"].contains(&kind) {
            return false;
        }
        let host = rest.split('/').next().unwrap_or_default();
        let host = host.rsplit('@').next().unwrap_or_default();
        let host = match host.strip_prefix('[') {
            Some(host) => host.split(']').next(),
            None => host.split(':').next(),
        };
        let host = host.unwrap_or_default().to_lowercase();
        !(["", "localhost", "::1", "0.0.0.0"].contains(&&*host) || host.starts_with("127."))
    }

    /// Chooses the same Docker as in the shell. Its folder isn’t needed for that.
    pub(super) fn docker_script(&self) -> String {
        exports(&[("DOCKER_HOST", &self.docker_host), ("DOCKER_CONTEXT", &self.docker_context)])
    }

    fn script(&self) -> String {
        let mut script = String::from("LC_ALL=C; export LC_ALL\n");
        match self.path.as_deref().filter(|path| !path.is_empty()) {
            Some(path) => script += &format!("PATH={}; export PATH\n", quoted(path)),
            None => {
                script += FOLDERS;
            }
        }
        script += &exports(&[
            ("KUBECONFIG", &self.kubeconfig),
            ("AWS_PROFILE", &self.aws_profile),
            ("AWS_DEFAULT_PROFILE", &self.aws_default_profile),
            ("AWS_CONFIG_FILE", &self.aws_config_file),
        ]);
        if let Some(directory) = self.directory.as_deref().filter(|_| self.depends_on_directory()) {
            script += &format!("{} || exit 1\n", go_to(directory));
        }
        script + FIND
    }
}

/// Sets variables as they are in the shell, unless it hasn’t told.
fn exports(variables: &[(&str, &Option<String>)]) -> String {
    let export = |(name, value): &(&str, &Option<String>)| match value.as_deref()? {
        "" => Some(format!("unset {name}\n")),
        value => Some(format!("{name}={}; export {name}\n", quoted(value))),
    };
    variables.iter().filter_map(export).collect()
}

/// What the kubeconfig chooses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub name: String,
    /// `None` if the kubeconfig names none, and then it is `default`.
    pub namespace: Option<String>,
}

impl Context {
    /// The name without what all clusters of an account have in common.
    pub fn short_name(&self) -> &str {
        let is_amazon = self.name.starts_with("arn:");
        self.name
            .rsplit_once('/')
            .filter(|(_, name)| is_amazon && !name.is_empty())
            .map_or(&self.name, |(_, name)| name)
    }
}

/// All that the kubeconfig has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contexts {
    pub current: Option<Context>,
    pub others: Vec<Context>,
}

/// What is wrong in a cluster, for a list of several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glance {
    /// The names of workloads, pods and nodes that don’t work.
    pub broken: Vec<String>,
    pub pods: usize,
    /// Whether there are more pods than were looked at.
    pub is_cut: bool,
    /// The only namespace that was looked at, if the user may not see all.
    pub namespace: Option<String>,
}

/// Reads from clusters with the `kubectl` of this Mac or a server, as in the user’s shell there. It never changes
/// anything, and nobody can be asked for a password here.
#[derive(Clone, Default)]
pub struct Kubectl {
    pub connection: Option<Arc<SshConnection>>,
    pub environment: Environment,
    /// Stops what it is asked at the moment, and all that comes later.
    pub is_cancelled: Arc<AtomicBool>,
}

impl Kubectl {
    /// The context and namespace that commands use without options. Blocks briefly.
    pub fn context(&self) -> Result<Option<Context>, FileError> {
        Ok(self.contexts()?.current)
    }

    /// The current context and all others. Blocks briefly.
    pub fn contexts(&self) -> Result<Contexts, FileError> {
        let script =
            format!("{}exec kubectl config view -o {} </dev/null\n", self.environment.script(), quoted(CONTEXTS));
        let output =
            script::run_within(self.connection.as_deref(), &script, LIMIT, CONFIG_PATIENCE, &self.is_cancelled);
        let output =
            output.map_err(explained)?.ok_or_else(|| message("kubectl took too long to read its settings."))?;
        Ok(contexts(&String::from_utf8_lossy(&output)))
    }

    /// Looks at one namespace or all of them. Blocks until done.
    pub fn look(&self, context: &str, namespace: Option<&str>) -> Result<Cluster, FileError> {
        self.look_within(context, namespace).map_err(|error| {
            // This may be why, and the cluster doesn’t tell.
            let expired = self.client_certificate(context).and_then(|certificate| certificate.expired());
            let Some(expired) = expired else { return error };
            let error = error.to_string();
            FileError::Message(match error == REFUSED {
                true => format!(
                    "The cluster doesn’t accept the login. Your client certificate {expired}. Get a new one, then try again."
                ),
                false => format!("Your client certificate for this cluster {expired}. {error}"),
            })
        })
    }

    /// Looks only for what is broken. Blocks until done.
    pub fn glance(&self, context: &Context) -> Result<Glance, FileError> {
        let look = |namespace: Option<&str>| {
            let within = namespace.map(|name| format!("/namespaces/{name}")).unwrap_or_default();
            let pods = format!("/api/v1{within}/pods?limit={PAGE}");
            let nodes = format!("/api/v1/nodes?limit={PAGE}");
            let output = self.ask(&context.name, &[("pods", pods.clone()), ("nodes", nodes)], PATIENCE)?;
            let parts = Parts::of(&output);
            let mut page = PodPage::read(parts.answer("pods")?)?;
            let mut cluster = Cluster::default();
            while let Some(next) = page.next.take() {
                cluster.add_pods(page);
                page = PodPage::default();
                let address = format!("{pods}&continue={}", percent_encoded(&next));
                let rest = (cluster.pod_count() < MAX_PODS)
                    .then(|| {
                        PodPage::read(
                            Parts::of(&self.ask(&context.name, &[("pods", address)], PATIENCE).ok()?)
                                .answer("pods")
                                .ok()?,
                        )
                        .ok()
                    })
                    .flatten();
                match rest {
                    Some(rest) => page = rest,
                    None => cluster.is_cut = true,
                }
            }
            cluster.add_pods(page);
            cluster.finish(&parts);
            Ok(cluster)
        };
        let usual = context.namespace.as_deref().unwrap_or("default");
        let (cluster, namespace) = match look(None) {
            Err(FileError::Message(error)) if error.contains("orbidden") => (look(Some(usual))?, Some(usual.into())),
            cluster => (cluster?, None),
        };
        let nodes = cluster.nodes.iter().filter(|node| !node.problems.is_empty()).map(|node| node.name.clone());
        let problems = cluster.problems.iter().filter(|problem| problem.severity == Severity::Broken);
        let mut broken: Vec<_> = nodes.chain(problems.map(|problem| problem.name().to_string())).collect();
        // One workload can be broken in several ways.
        let mut seen = HashSet::new();
        broken.retain(|name| seen.insert(name.clone()));
        Ok(Glance { broken, pods: cluster.pod_count(), is_cut: cluster.is_cut, namespace })
    }

    fn look_within(&self, context: &str, namespace: Option<&str>) -> Result<Cluster, FileError> {
        let started = Instant::now();
        let within = match namespace {
            // It becomes a part of an address.
            Some(name) if !is_name(name) => return Err(message("That isn’t the name of a namespace.")),
            Some(name) => format!("/namespaces/{name}"),
            None => String::new(),
        };
        let pods = format!("/api/v1{within}/pods?limit={PAGE}");
        let requests = [
            ("pods", pods.clone()),
            ("deployments", format!("/apis/apps/v1{within}/deployments?limit={PAGE}")),
            ("statefulsets", format!("/apis/apps/v1{within}/statefulsets?limit={PAGE}")),
            ("daemonsets", format!("/apis/apps/v1{within}/daemonsets?limit={PAGE}")),
            ("events", format!("/api/v1{within}/events?limit={PAGE}&fieldSelector=type%3DWarning")),
            ("nodes", format!("/api/v1/nodes?limit={PAGE}")),
            ("groups", "/apis".into()),
        ];
        let output = self.ask(context, &requests, PATIENCE)?;
        let parts = Parts::of(&output);
        let mut page = PodPage::read(parts.answer("pods")?)?;
        let mut cluster = Cluster::default();
        // Each page is read and dropped before the next, so that a big cluster doesn’t fill the memory.
        while let Some(next) = page.next.take() {
            cluster.add_pods(page);
            if cluster.pod_count() >= MAX_PODS || started.elapsed() > PAGES_PATIENCE {
                // What hasn’t started is found among all of them, also if there are too many to look at.
                let waiting = format!("{pods}&fieldSelector=status.phase%21%3DRunning%2Cstatus.phase%21%3DSucceeded");
                if let Ok(rest) = self.ask(context, &[("pods", waiting)], PATIENCE)
                    && let Ok(page) = Parts::of(&rest).answer("pods").and_then(PodPage::read)
                {
                    cluster.add_pods(page);
                }
                cluster.is_cut = true;
                page = PodPage::default();
                break;
            }
            let rest = self.ask(context, &[("pods", format!("{pods}&continue={}", percent_encoded(&next)))], PATIENCE);
            match rest.and_then(|rest| PodPage::read(Parts::of(&rest).answer("pods")?)) {
                Ok(next) => page = next,
                // The place in the list is only kept for some minutes.
                Err(_) => {
                    cluster.is_cut = true;
                    page = PodPage::default();
                    break;
                }
            }
        }
        cluster.add_pods(page);
        cluster.finish(&parts);
        // Many clusters have none of this, or it doesn’t answer. That is no news, so there is no note.
        let extensions = parts.answer("groups").ok().and_then(Extensions::read);
        let measures = extensions.as_ref().is_none_or(Extensions::measures_usage);
        let usage = measures.then(|| vec![("usage", format!("/apis/metrics.k8s.io/v1beta1{within}/pods"))]);
        let has_certificates = extensions.as_ref().is_some_and(Extensions::has_certificates);
        let checks = cluster_checks::requests(&within, PAGE, has_certificates);
        let deliveries = extensions.map(|extensions| extensions.requests()).filter(|requests| !requests.is_empty());
        let asked: Vec<_> = deliveries.iter().flatten().map(|(name, _)| *name).collect();
        let ask_for = |requests: Option<Vec<_>>, patience| self.ask(context, &requests?, patience).ok();
        let ask = |requests| ask_for(requests, EXTRAS_PATIENCE);
        let (usage, versions, checks, deliveries, certificate) = thread::scope(|scope| {
            let usage = scope.spawn(|| ask(usage));
            let versions = scope.spawn(|| self.versions(context, &within));
            let checks = scope.spawn(|| ask_for(Some(checks), CHECKS_PATIENCE));
            let deliveries = ask(deliveries);
            // Not at the same time as all others, because servers limit how much a login does at once.
            let certificate = self.client_certificate(context);
            (usage.join().ok().flatten(), versions.join().ok(), checks.join().ok().flatten(), deliveries, certificate)
        });
        cluster.add_findings(&Parts::of(&checks.unwrap_or_default()));
        if let Some(finding) = certificate.and_then(|certificate| certificate.finding()) {
            cluster.add_login(finding);
        }
        match versions {
            Some(Ok(versions)) => cluster.add_rollouts(versions),
            _ => cluster.notes.push("What was changed lately couldn’t be read.".into()),
        }
        if let Some(output) = usage {
            cluster.add_usage(&Parts::of(&output));
        }
        let deliveries = deliveries.unwrap_or_default();
        (cluster.deliveries, cluster.are_deliveries_cut) =
            gitops::deliveries(&Parts::of(&deliveries), &asked, namespace);
        Ok(cluster)
    }

    /// The versions of all deployments, or as many as can be read in a short time.
    fn versions(&self, context: &str, within: &str) -> Result<Versions, FileError> {
        let started = Instant::now();
        let address = format!("/apis/apps/v1{within}/replicasets?limit={PAGE}");
        let mut versions = Versions::default();
        let first = self.ask(context, &[("replicasets", address.clone())], CHECKS_PATIENCE)?;
        versions.add(&Parts::of(&first))?;
        for _ in 1..VERSION_PAGES {
            let Some(next) = versions.next.as_ref().filter(|_| started.elapsed() < CHECKS_PATIENCE) else { break };
            let address = format!("{address}&continue={}", percent_encoded(next));
            let page = self.ask(context, &[("replicasets", address)], CHECKS_PATIENCE);
            if page.and_then(|page| versions.add(&Parts::of(&page))).is_err() {
                break;
            }
        }
        Ok(versions)
    }

    /// `None` if the user logs in with something else, or it can’t be read.
    fn client_certificate(&self, context: &str) -> Option<ClientCertificate> {
        let script = format!("{}CONTEXT={}\n{}", self.environment.script(), quoted(context), client_certificate::LOOK);
        let output =
            script::run_within(self.connection.as_deref(), &script, ERROR_LENGTH, CONFIG_PATIENCE, &self.is_cancelled);
        ClientCertificate::read(&String::from_utf8_lossy(&output.ok()??))
    }

    /// The names of all namespaces, as far as there aren’t too many. Not everybody may see them.
    pub fn namespaces(&self, context: &str) -> Result<Vec<String>, FileError> {
        let output = self.ask(context, &[("namespaces", format!("/api/v1/namespaces?limit={PAGE}"))], PATIENCE)?;
        namespaces(Parts::of(&output).answer("namespaces")?)
    }

    fn ask(&self, context: &str, requests: &[(&str, String)], patience: Duration) -> Result<String, FileError> {
        let mut script = format!("{}CONTEXT={}\n{ASK}", self.environment.script(), quoted(context));
        for (name, address) in requests {
            script += &format!("ask {name} {}\n", quoted(address));
        }
        script += "exit 0\n";
        let output = script::run_within(self.connection.as_deref(), &script, LIMIT, patience, &self.is_cancelled)
            .map_err(explained)?;
        let output = output.ok_or_else(|| message(TOO_LONG))?;
        Ok(String::from_utf8(output).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
    }
}

const REFUSED: &str = "The cluster doesn’t accept the login. Log in from the terminal, then try again.";
const TOO_LONG: &str = "The cluster or the login to it took too long. Try a kubectl command in the terminal.";

/// What the script has printed for each request.
pub(super) struct Parts<'a> {
    parts: Vec<(&'a str, &'a str)>,
}

impl<'a> Parts<'a> {
    fn of(output: &'a str) -> Self {
        Self { parts: output.split(PART).filter_map(|part| part.split_once('\n')).collect() }
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.parts.iter().any(|(part, _)| *part == name)
    }

    /// The JSON for a request, or why there is none.
    pub(super) fn answer(&self, name: &str) -> Result<&'a str, FileError> {
        let part = self.parts.iter().find(|(part, _)| *part == name);
        let (_, text) = part.ok_or_else(|| message("The cluster stopped answering."))?;
        let (answer, end) = text.rsplit_once(STATUS).ok_or_else(|| message("The cluster stopped answering."))?;
        match end.split_once('\n') {
            Some(("0", _)) => Ok(answer),
            Some((status, said)) => Err(FileError::Message(reason(status, said))),
            None => Err(message("The cluster stopped answering.")),
        }
    }
}

fn message(text: &str) -> FileError {
    FileError::Message(text.into())
}

fn explained(error: FileError) -> FileError {
    match error {
        FileError::Message(text) if text.contains("thedott-no-kubectl") => {
            message("kubectl wasn’t found on this computer.")
        }
        FileError::Message(text) => FileError::Message(shortened(&text)),
        error => error,
    }
}

/// Says in plain words why a request failed, followed by what `kubectl` said.
fn reason(status: &str, said: &str) -> String {
    if status == TIMED_OUT {
        return TOO_LONG.into();
    }
    // Lines such as `E1224 09:30:00.123456    4242 memcache.go:265] …` repeat what is said at the end.
    let is_log = |line: &str| {
        let mut letters = line.chars();
        letters.next().is_some_and(|c| "EWIF".contains(c)) && letters.take(4).filter(char::is_ascii_digit).count() == 4
    };
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty() && !is_log(line)).collect();
    let Some(last) = lines.last() else { return "kubectl failed without saying why.".into() };
    let has = |text: &str| last.contains(text);
    if has("getting credentials") || has("exec plugin") {
        // The program that logs in says more than kubectl does about it.
        let detail = lines.iter().rev().nth(1).unwrap_or(last);
        return format!("The login failed. Log in from the terminal, then try again. {}", shortened(detail));
    }
    if has("Unauthorized") || has("must be logged in") || has("provide credentials") {
        return REFUSED.into();
    }
    if said.contains("unknown flag") {
        return "This kubectl is too old for an overview. Install a newer one.".into();
    }
    let is_unreachable = ["Unable to connect", "was refused", "dial tcp", "i/o timeout", "deadline exceeded"];
    if is_unreachable.into_iter().any(has) {
        return format!("The cluster can’t be reached. {}", shortened(last));
    }
    shortened(last)
}

fn shortened(text: &str) -> String {
    let text = text.trim_start_matches("error: ").trim_start_matches("Error from server ");
    one_line(text, ERROR_LENGTH)
}

/// Reads the name of the current context, and then every context with its namespace.
fn contexts(text: &str) -> Contexts {
    let mut lines = text.lines();
    let current = lines.next().unwrap_or_default();
    let context = |name: &str, namespace: Option<&str>| {
        // A name that can’t be shown can’t be put into a command either.
        let is_shown = !name.is_empty() && without_disguises(name) == name;
        let namespace = namespace.filter(|namespace| is_name(namespace)).map(String::from);
        is_shown.then(|| Context { name: name.into(), namespace })
    };
    let all = lines.filter_map(|line| line.rsplit_once('\t'));
    let (chosen, others): (Vec<_>, Vec<_>) = all.partition(|(name, _)| *name == current);
    Contexts {
        current: context(current, chosen.first().map(|(_, namespace)| *namespace)),
        others: others.into_iter().filter_map(|(name, namespace)| context(name, Some(namespace))).collect(),
    }
}

/// Whether this can be the name of something in a cluster, where names are parts of addresses.
pub(super) fn is_name(text: &str) -> bool {
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || "-._:".contains(c);
    (1..=253).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.chars().all(is_allowed)
}
