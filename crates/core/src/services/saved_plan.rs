use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use crate::services::plain_text::is_hidden;
use crate::services::shell_integration::quoted;
use crate::services::terraform_plan::TerraformPlan;
use crate::services::user_tool::{Failure, Problem, Question, message};
use crate::services::{SshConnection, timestamp};

const FILES_LIMIT: usize = 256 * 1024;
const MAX_FILES: usize = 20;
/// The JSON also holds the whole state and configuration.
const PLAN_LIMIT: usize = 64 * 1024 * 1024;
const LOOKING_TIME: Duration = Duration::from_secs(30);
/// Starts the programs of all providers, which can have hundreds of megabytes.
const READING_TIME: Duration = Duration::from_secs(180);

/// A plan is a ZIP file that starts with a file named `tfplan`. One that is kept in HCP Terraform, or one that OpenTofu
/// has encrypted, is a small JSON file.
const FIND: &str = r##"
for file in ./* ./.*; do
  [ -f "$file" ] && [ -r "$file" ] || continue
  case $file in *.tf|*.tf.json|*.tofu|*.tofu.json|*.tfvars|*.tfvars.json|*.tfstate|*.tfstate.*|*.hcl|*[[:cntrl:]]*) continue ;; esac
  start=$(head -c 36 "$file" 2>/dev/null | LC_ALL=C tr -dc '[:print:]')
  case $start in
    PK*tfplan) kind=local ;;
    "{"*) head -c 4096 "$file" | grep -q '"remote_plan_format"' && kind=remote ||
      { head -c 4096 "$file" | grep -q '"encrypted_data"' && kind=encrypted; } || continue ;;
    *) continue ;;
  esac
  time=$(stat -c %Y "$file" 2>/dev/null || stat -f %m "$file" 2>/dev/null) || continue
  newer=$(find . -maxdepth 1 -type f \( -name '*.tf' -o -name '*.tf.json' -o -name '*.tofu' -o -name '*.tofu.json' -o -name '*.tfvars' -o -name '*.tfvars.json' \) -newer "$file" 2>/dev/null | head -n 1)
  printf '%s\t%s\t%s\t%s\n' "$time" "$kind" "${newer:+changed}" "${file#./}"
done
config=$(find . -maxdepth 1 -type f \( -name '*.tf' -o -name '*.tf.json' -o -name '*.tofu' -o -name '*.tofu.json' \) 2>/dev/null | head -n 1)
[ -z "$config" ] || printf 'config\n'
"##;

/// Without `CHECKPOINT_DISABLE` Terraform would ask its maker about new versions. Both programs are tried, the more
/// likely one first, because each only reads its own plans.
const SHOW: &str = r##"
export CHECKPOINT_DISABLE=1 TF_IN_AUTOMATION=1 TF_INPUT=0; unset TF_LOG TF_LOG_CORE TF_LOG_PROVIDER
if grep -q 'registry\.opentofu\.org' .terraform.lock.hcl 2>/dev/null || [ -n "$(find . -maxdepth 1 -name '*.tofu' 2>/dev/null | head -n 1)" ]; then
  [ $# -lt 2 ] || set -- "$2" "$1"
fi
# Reading a plan starts the providers in this folder. Nobody has chosen those that came with the repository.
if [ -n "$(git ls-files -- .terraform 2>/dev/null | head -n 1)" ]; then echo 'thedott-foreign-providers' >&2; exit 1; fi
first=
for tool do
  said=$("$tool" show -json -no-color "$FILE" 2>&1 1>&4 4>&-) && { printf '\002%s' "${tool##*/}"; exit 0; }
  [ -n "$first" ] || first="${tool##*/}: $said"
done 4>&1
printf '%s' "$first" >&2
exit 1
"##;

/// A file with a plan in the folder of a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanFile {
    pub name: String,
    pub changed: SystemTime,
    /// Whether the configuration was changed after it was made.
    pub is_outdated: bool,
    /// Whether the plan itself is kept in HCP Terraform.
    pub is_remote: bool,
}

/// What a folder has to do with Terraform.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plans {
    /// The latest first.
    pub files: Vec<PlanFile>,
    pub has_configuration: bool,
    /// The program that is installed there, if any.
    pub tool: Option<&'static str>,
}

/// Looks for saved plans in a folder on this Mac or a server. Blocks until done, like the next one.
pub fn find(connection: Option<&SshConnection>, folder: &str, is_cancelled: &AtomicBool) -> Result<Plans, Problem> {
    let ask = |programs: &[&str], script: &str| {
        Question { connection, folder, programs, script, limit: FILES_LIMIT, time: LOOKING_TIME, is_cancelled }
            .ask(|_| false)
    };
    // Every system has this one, so the files are found also if Terraform is missing.
    let output = ask(&["sh"], FIND).map_err(|failure| problem(failure, None))?;
    let output = String::from_utf8_lossy(&output);
    let mut plans = Plans { has_configuration: output.lines().any(|line| line == "config"), ..Plans::default() };
    plans.files = output.lines().filter_map(plan_file).collect();
    plans.files.sort_by(|a, b| b.changed.cmp(&a.changed).then_with(|| a.name.cmp(&b.name)));
    plans.files.truncate(MAX_FILES);
    if plans.files.is_empty() && plans.has_configuration {
        let tool = "grep -q 'registry\\.opentofu\\.org' .terraform.lock.hcl 2>/dev/null && [ $# = 2 ] && tool=$2; echo ${tool##*/}";
        // Which one it is only matters for the command that is offered.
        let found = ask(&["terraform", "tofu"], tool).unwrap_or_default();
        plans.tool = ["terraform", "tofu"].into_iter().find(|tool| found.starts_with(tool.as_bytes()));
    }
    Ok(plans)
}

fn plan_file(line: &str) -> Option<PlanFile> {
    let mut parts = line.splitn(4, '\t');
    let changed = timestamp::system_time(parts.next()?.parse().ok()?)?;
    let kind = parts.next()?;
    let is_outdated = !parts.next()?.is_empty();
    // A name that can’t be shown as it is can’t be put into a command either.
    let name = parts.next().filter(|name| !name.contains(is_hidden))?;
    Some(PlanFile { name: name.into(), changed, is_outdated, is_remote: kind == "remote" })
}

/// Reads a plan, and returns it with the program that could read it. This only needs the providers that `init` has
/// installed, no login.
pub fn read(
    connection: Option<&SshConnection>,
    folder: &str,
    file: &str,
    is_cancelled: &AtomicBool,
) -> Result<(TerraformPlan, &'static str), Problem> {
    // A name could look like an option.
    let script = format!("FILE={}\n{SHOW}", quoted(&format!("./{file}")));
    let programs = ["terraform", "tofu"];
    let question = Question {
        connection,
        folder,
        programs: &programs,
        script: &script,
        limit: PLAN_LIMIT,
        time: READING_TIME,
        is_cancelled,
    };
    let output = question.ask(|_| false).map_err(|failure| problem(failure, Some(file)))?;
    let end = output.iter().rposition(|byte| *byte == 2).unwrap_or(output.len());
    let tool = if output.get(end + 1..) == Some(b"tofu") { "tofu" } else { "terraform" };
    let plan = TerraformPlan::parse(&output[..end])
        .map_err(|reason| Problem::new("The plan couldn’t be read", reason, None))?;
    Ok((plan, tool))
}

/// The command that makes a plan which can be reviewed here.
pub fn plan_command(tool: Option<&str>) -> String {
    format!("{} plan -out=tfplan", tool.unwrap_or("terraform"))
}

/// The command that does what a plan says, and nothing else.
pub fn apply_command(tool: &str, file: &str) -> String {
    format!("{tool} apply {}", argument(file))
}

/// The command that shows a plan which can’t be read here.
pub fn show_command(tool: &str, file: &str) -> String {
    format!("{tool} show {}", argument(file))
}

fn argument(file: &str) -> String {
    let is_plain = file.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    match file {
        file if file.starts_with('-') => quoted(&format!("./{file}")),
        file if is_plain => file.into(),
        file => quoted(file),
    }
}

fn problem(failure: Failure, file: Option<&str>) -> Problem {
    let text = match failure {
        Failure::Missing => {
            let detail = "Reading a plan needs the terraform or tofu that made it, on the same computer.";
            return Problem::new("Terraform isn’t installed here", detail, None);
        }
        Failure::Other(error) => return Problem::new("The plan couldn’t be read", error.to_string(), None),
        Failure::Said { text, .. } => text,
    };
    if text.contains("thedott-foreign-providers") {
        let detail = "Reading the plan would start programs from the .terraform folder that is part of this \
                      repository. If you trust them, read the plan in the terminal.";
        let command = file.map(|file| show_command("terraform", file));
        return Problem::new("This repository brings its own providers", detail, command);
    }
    // Lines are broken anywhere in its frames.
    let said = message(&text);
    let (tool, said) = match said.split_once(": ") {
        Some((tool @ ("terraform" | "tofu"), said)) => (tool, said),
        _ => ("terraform", &*said),
    };
    let has = |signs: &[&str]| signs.iter().any(|sign| said.contains(sign));
    let (title, advice, command) = if has(&["different Terraform versions", "different versions of", "earlier version"])
    {
        let advice = "A plan can only be read by the version that made it. Use that one, or make a new plan.";
        ("Another version made this plan", advice, Some(plan_command(Some(tool))))
    } else if has(&["unsupported plan file format", "format version"]) {
        ("Another version made this plan", "Make a new plan with the version you have.", Some(plan_command(Some(tool))))
    } else if has(&["encrypted"]) {
        let advice = "OpenTofu needs the key that the plan was encrypted with. Open it in a terminal that has it.";
        ("This plan is encrypted", advice, file.map(|file| show_command(tool, file)))
    } else if has(&[
        " init",
        "Inconsistent dependency lock file",
        "Failed to load plugin schemas",
        "Module not installed",
        "no package for",
        "plugins are not installed",
        "not cached in",
    ]) {
        let advice = "The providers of this configuration aren’t installed in this folder. Run init, and try again.";
        ("The folder isn’t ready", advice, Some(format!("{tool} init")))
    } else {
        ("The plan couldn’t be read", "", None)
    };
    Problem::new(title, format!("{advice} It said: {said}").trim_start(), command)
}
