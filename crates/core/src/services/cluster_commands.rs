use crate::models::file_item::file_name;
use crate::services::cluster::Workload;
use crate::services::risky_commands::{
    self, AimedRisk, Target, all_commands, is_chain_certain, is_rehearsal, named, plain_words, value, without_wrappers,
};
use crate::services::shell_integration::{quoted, word};

/// Programs that work with the current context, also under the names that many give them.
const TOOLS: [&str; 18] = [
    "kubectl",
    "k",
    "kubecolor",
    "oc",
    "helm",
    "helmfile",
    "k9s",
    "kubectx",
    "kubens",
    "stern",
    "flux",
    "argocd",
    "istioctl",
    "cilium",
    "linkerd",
    "velero",
    "skaffold",
    "tilt",
];

/// Whether a line runs a program that works with a cluster.
pub fn uses_cluster(line: &str) -> bool {
    all_commands(line).iter().any(|words| {
        let name = without_wrappers(words).first().map(|name| name.rsplit('/').next().unwrap_or(name));
        name.is_some_and(|name| TOOLS.contains(&name) || carries_kubectl(name))
    })
}

/// Makes all terminals with this kubeconfig work with another cluster.
pub fn switch(context: &str) -> String {
    format!("kubectl config use-context {}", word(context))
}

/// All that a line could break in clusters, in the order it would.
pub fn risks(line: &str) -> Vec<AimedRisk> {
    let mut current = Target::Current;
    let mut risks = Vec::new();
    let is_certain = is_chain_certain(line);
    for words in all_commands(line) {
        let command = without_wrappers(&words);
        let before = &words[..words.len() - command.len()];
        let sets_config = |words: &[String]| words.iter().any(|word| word.starts_with("KUBECONFIG="));
        let Some((name, arguments)) = command.split_first() else {
            if sets_config(before) {
                current = Target::Unknown;
            }
            continue;
        };
        let name = name.rsplit('/').next().unwrap_or(name);
        if let Some(risk) = risk_of(name, arguments) {
            // Another user has another kubeconfig.
            let is_other_user = before.iter().any(|word| matches!(word.as_str(), "sudo" | "doas"));
            let current = if is_other_user || sets_config(before) { &Target::Unknown } else { &current };
            // It has a login of its own.
            let current = if name == "argocd" { &Target::Unknown } else { current };
            risks.push(AimedRisk { risk, target: target(arguments).unwrap_or_else(|| current.clone()) });
        }
        if let Some(changed) = context_after(name, arguments) {
            current = if is_certain { changed } else { Target::Unknown };
        }
    }
    risks
}

/// `k3s kubectl` and the like.
fn carries_kubectl(name: &str) -> bool {
    matches!(name, "k3s" | "microk8s" | "minikube")
}

pub(super) fn risk_of(name: &str, arguments: &[String]) -> Option<&'static str> {
    if carries_kubectl(name) {
        let start = arguments.iter().position(|argument| argument == "kubectl")? + 1;
        let rest = &arguments[start..];
        return kubectl_risk(rest.strip_prefix(&["--".to_string()]).unwrap_or(rest));
    }
    match name {
        "kubectl" | "k" | "kubecolor" | "oc" => kubectl_risk(arguments),
        "helm" => helm_risk(arguments),
        "helmfile" | "flux" | "argocd" | "istioctl" | "cilium" | "linkerd" | "velero" | "skaffold" | "tilt" => {
            tool_risk(name, arguments)
        }
        _ => None,
    }
}

fn kubectl_risk(arguments: &[String]) -> Option<&'static str> {
    let mut parts = arguments.splitn(2, |argument| argument == "--");
    let (arguments, inside) = (parts.next()?, parts.next());
    if is_rehearsal(arguments) {
        return None;
    }
    let is_on = |name: &str| arguments.iter().any(|argument| argument == name || *argument == format!("{name}=true"));
    let mut words = plain_words("kubectl", arguments);
    let changes = "It changes what runs in the cluster.";
    match words.next()? {
        "delete" => Some("It deletes things in the cluster."),
        "apply" if is_on("--prune") => Some("It deletes what isn’t in the files from the cluster."),
        "apply" if is_on("--force") => Some("It can delete things in the cluster and create them again."),
        "replace" if is_on("--force") => Some("It deletes things in the cluster and creates them again."),
        "drain" => Some("It moves everything away from a node."),
        "cordon" => Some("It keeps new pods away from a node."),
        "scale" if value(arguments, "--replicas") == Some("0") => Some("It stops all pods of a workload."),
        "scale" | "replace" | "edit" | "apply" | "patch" | "set" | "taint" => Some(changes),
        "rollout" => match words.next()? {
            "undo" => Some("It goes back to an earlier version."),
            "restart" => Some("It restarts all pods of a workload."),
            _ => None,
        },
        // OpenShift has some of them here.
        "adm" => match words.next()? {
            "drain" => Some("It moves everything away from a node."),
            "cordon" => Some("It keeps new pods away from a node."),
            "taint" => Some(changes),
            _ => None,
        },
        "exec" => risky_commands::risk_of(inside?, 2),
        _ => None,
    }
}

fn helm_risk(arguments: &[String]) -> Option<&'static str> {
    if is_rehearsal(arguments) {
        return None;
    }
    match plain_words("helm", arguments).next()? {
        "uninstall" | "delete" | "del" | "un" => Some("It removes a release from the cluster."),
        "rollback" => Some("It goes back to an earlier version."),
        "upgrade" | "install" => Some("It changes what runs in the cluster."),
        _ => None,
    }
}

/// Of programs whose options aren’t known here, so that the value of one may be among the first words.
fn tool_risk(name: &str, arguments: &[String]) -> Option<&'static str> {
    if is_rehearsal(arguments) {
        return None;
    }
    let words: Vec<_> = plain_words(name, arguments).take(4).collect();
    let has = |wanted: &[&str]| words.iter().any(|word| wanted.contains(word));
    if has(&["destroy", "delete", "uninstall", "down"]) {
        return Some("It removes things from the cluster.");
    }
    let changes = ["apply", "sync", "rollback", "restore", "install", "upgrade", "deploy", "bootstrap"];
    has(&changes).then_some("It changes what runs in the cluster.")
}

/// The cluster that the options name, or `None` if they leave it open.
fn target(arguments: &[String]) -> Option<Target> {
    let arguments = arguments.split(|argument| argument == "--").next()?;
    let has = |name: &str| value(arguments, name).is_some();
    if ["--cluster", "--server", "-s", "--kube-apiserver"].into_iter().any(has) {
        return Some(Target::Unknown);
    }
    match value(arguments, "--context").or_else(|| value(arguments, "--kube-context")) {
        Some(name) => Some(named(name)),
        None => has("--kubeconfig").then_some(Target::Unknown),
    }
}

/// The current context after a command that may have changed it.
fn context_after(name: &str, arguments: &[String]) -> Option<Target> {
    let has = |wanted: &str| arguments.iter().any(|argument| argument == wanted);
    match name {
        "kubectl" | "k" | "kubecolor" | "oc" => {
            let mut words = plain_words("kubectl", arguments);
            match (words.next()?, words.next()) {
                ("config", Some("use-context" | "use")) => Some(words.next().map_or(Target::Unknown, named)),
                ("config", Some("set" | "unset" | "rename-context")) | ("login" | "project", _) => {
                    Some(Target::Unknown)
                }
                _ => None,
            }
        }
        // Without a name it only lists them or asks.
        "kubectx" | "kctx" => Some(arguments.first().map_or(Target::Unknown, |name| named(name))),
        "export" | "unset" | "declare" | "typeset" | "source" | "." => {
            let is_config = |word: &String| word.starts_with("KUBECONFIG");
            (matches!(name, "source" | ".") || arguments.iter().any(is_config)).then_some(Target::Unknown)
        }
        // How the clouds and local clusters hand out their logins.
        _ if has("update-kubeconfig") || has("get-credentials") => Some(Target::Unknown),
        "kind" | "minikube" | "k3d" | "tsh" => Some(Target::Unknown),
        // Another command prints what is run.
        _ if name.contains('$') => Some(Target::Unknown),
        _ => None,
    }
}

/// How many containers are followed at once. `kubectl` refuses if there are more.
const MAX_LOGS: usize = 50;
/// How much of the name of a cron job is taken over, as a job may have 63 letters in all.
const LONGEST_RUN: usize = 40;

/// Where a command for `kubectl` works. Each command names both, because the current ones can change at any time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub context: String,
    pub namespace: String,
}

impl Place {
    fn command(&self, action: &str, rest: &str) -> String {
        let (context, namespace) = (quoted(&self.context), quoted(&self.namespace));
        format!("kubectl {action} --context={context} --namespace={namespace}{rest}")
    }

    /// The log of a pod, or of a workload such as `deployment/web`.
    pub fn log(&self, object: &str, container: Option<&str>, is_previous: bool) -> String {
        let container = container.map(|name| format!(" --container={}", quoted(name))).unwrap_or_default();
        let which = if is_previous { " --previous" } else { "" };
        self.command(&format!("logs {}", quoted(object)), &format!("{container} --tail=200{which}"))
    }

    /// Follows the logs of all pods of a workload. By its name, `kubectl` would only take one of them.
    pub fn workload_log(&self, workload: &Workload) -> String {
        let Some(labels) = &workload.labels else { return self.log(&workload.owner.object(), None, false) };
        let options = format!(" --all-containers --prefix --tail=50 --max-log-requests={MAX_LOGS}");
        self.command(&format!("logs --follow --selector={}", quoted(labels)), &options)
    }

    pub fn describe(&self, object: &str) -> String {
        self.command(&format!("describe {}", quoted(object)), "")
    }

    pub fn annotate(&self, object: &str, mark: &str) -> String {
        self.command(&format!("annotate {} {mark} --overwrite", quoted(object)), "")
    }

    pub fn shell(&self, pod: &str, container: &str) -> String {
        let container = quoted(container);
        self.command(&format!("exec -it {}", quoted(&format!("pod/{pod}"))), &format!(" --container={container} -- sh"))
    }

    pub fn forward(&self, pod: &str, port: u16) -> String {
        // Ports below 1024 are only for administrators on many computers, so any free one is taken for them.
        let ports = if port < 1024 { format!(":{port}") } else { format!("{port}:{port}") };
        self.command(&format!("port-forward {}", quoted(&format!("pod/{pod}"))), &format!(" {ports}"))
    }

    pub fn restart(&self, workload: &str) -> String {
        self.command(&format!("rollout restart {}", quoted(workload)), "")
    }

    pub fn undo(&self, workload: &str) -> String {
        self.command(&format!("rollout undo {}", quoted(workload)), "")
    }

    /// Runs a cron job once. The time makes the name of the run another one each time.
    pub fn run_now(&self, cron_job: &str, now: i64) -> String {
        let name = cron_job.get(..LONGEST_RUN).unwrap_or(cron_job).trim_end_matches(['-', '.']);
        let from = quoted(&format!("--from=cronjob/{cron_job}"));
        self.command(&format!("create job {} {from}", quoted(&format!("{name}-manual-{now}"))), "")
    }
}

/// The shell that `kubectl exec` was to start, if the image doesn’t have it.
pub fn missing_shell<'a>(command: &'a str, output: &str) -> Option<&'a str> {
    let shell = command.trim().split_once(" -- ")?.1.trim();
    let name = Some(file_name(shell)).filter(|name| matches!(*name, "sh" | "bash" | "ash" | "zsh"))?;
    let missing = format!("exec: \"{shell}\": ");
    // Another program that is missing would say the same of itself.
    let is_missing = |line: &str| {
        let said = line.replace('\\', "");
        let said = said.split_once(&missing).map(|(_, said)| said);
        said.is_some_and(|said| said.contains("executable file not found") || said.contains("no such file"))
    };
    output.lines().any(is_missing).then_some(name)
}

/// The command that adds a container with a shell and tools to a pod, after one that failed because its image has none.
pub fn debug_instead(command: &str, output: &str) -> Option<String> {
    let (command, _) = command.trim().split_once(" -- ").filter(|_| missing_shell(command, output) == Some("sh"))?;
    let is_simple = !command.contains(['|', ';', '&', '`', '$', '\n']);
    if !is_simple {
        return None;
    }
    let mut words = command.split_whitespace();
    let mut debug = String::from(words.next().filter(|word| file_name(word) == "kubectl")?);
    let mut is_exec = false;
    for word in words {
        let word = match word {
            "exec" if !is_exec => {
                is_exec = true;
                "debug".into()
            }
            "-c" | "--container" => "--target".into(),
            word => word.replacen("--container=", "--target=", 1),
        };
        // It only works for a pod, not for one of a deployment.
        let kind = word.trim_start_matches(['\'', '"']).split_once('/').map(|(kind, _)| kind);
        if !word.starts_with('-') && kind.is_some_and(|kind| !matches!(kind, "pod" | "pods" | "po")) {
            return None;
        }
        debug = format!("{debug} {word}");
    }
    is_exec.then(|| format!("{debug} --image=busybox:stable --profile=general -- sh"))
}

/// Nodes belong to no namespace.
pub fn describe_node(context: &str, node: &str) -> String {
    format!("kubectl describe {} --context={}", quoted(&format!("node/{node}")), quoted(context))
}

/// Shows with what the user logs in. `kubectl` leaves out what is secret.
pub(super) fn show_login(context: &str) -> String {
    format!("kubectl config view --minify --context={}", quoted(context))
}
