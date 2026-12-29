use std::collections::BTreeMap;

use serde::Deserialize;

use crate::services::ci_log::{name, quote};
use crate::services::plain_text::{cut, without_disguises};
use crate::services::terraform_values::{Change, UNKNOWN};

pub use crate::services::terraform_values::AttributeChange;

/// More than this isn’t read by anyone.
const MAX_ATTRIBUTES: usize = 60;
const LONGEST_ADDRESS: usize = 300;
const SENT_CHANGES: usize = 150;
const SENT_ATTRIBUTES: usize = 12;

/// What a plan of Terraform or OpenTofu would do, the most dangerous first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerraformPlan {
    pub changes: Vec<PlannedChange>,
    pub outputs: Vec<AttributeChange>,
    /// The names of the actions that are run, such as starting a function.
    pub actions: Vec<String>,
    /// What the user should know before applying it.
    pub notes: Vec<String>,
    pub can_apply: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedChange {
    pub address: String,
    pub kind: PlanKind,
    /// Why it is deleted or replaced, or something else about it.
    pub reason: Option<String>,
    /// Those that force a replacement come first.
    pub attributes: Vec<AttributeChange>,
    /// How many more attributes change.
    pub left_out: usize,
}

/// In the order of danger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlanKind {
    Delete,
    Replace,
    /// Something that is newer than this app.
    Other,
    /// Goes on to exist, but isn’t managed any more.
    Forget,
    Update,
    Create,
    /// Only its address changes, or it is taken over as it is.
    Adopt,
    Read,
}

impl PlanKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Delete => "Deleted",
            Self::Replace => "Replaced",
            Self::Other => "Unknown actions",
            Self::Forget => "No longer managed",
            Self::Update => "Changed",
            Self::Create => "Created",
            Self::Adopt => "Moved or imported",
            Self::Read => "Read",
        }
    }

    pub fn is_dangerous(self) -> bool {
        self <= Self::Other
    }
}

#[derive(Deserialize)]
struct Plan {
    format_version: Option<String>,
    #[serde(default)]
    resource_changes: Vec<ResourceChange>,
    #[serde(default)]
    resource_drift: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    deferred_changes: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    output_changes: BTreeMap<String, Change>,
    #[serde(default)]
    action_invocations: Vec<ActionInvocation>,
    /// Missing in older versions, like the next two.
    applyable: Option<bool>,
    complete: Option<bool>,
    #[serde(default)]
    errored: bool,
}

#[derive(Deserialize)]
struct ResourceChange {
    address: String,
    previous_address: Option<String>,
    #[serde(default)]
    mode: String,
    deposed: Option<String>,
    change: Change,
    action_reason: Option<String>,
}

#[derive(Deserialize)]
struct ActionInvocation {
    address: String,
}

impl TerraformPlan {
    /// Reads what `terraform show -json` prints for a saved plan.
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        let plan: Plan = serde_json::from_slice(json).map_err(|error| {
            // The message can hold a piece of the plan, so only the place is told.
            format!("The plan couldn’t be understood, at line {}, column {}.", error.line(), error.column())
        })?;
        // The documentation says that only a new first number can change what is there already.
        match plan.format_version.as_deref().map(|version| version.split('.').next().unwrap_or_default()) {
            Some("0" | "1") => {}
            Some(_) => {
                return Err("This plan has a newer format than thedott.dev knows. Read it in the terminal.".into());
            }
            None => return Err("This isn’t a plan. It may be a state file.".into()),
        }
        let mut changes: Vec<_> = plan.resource_changes.iter().filter_map(planned).collect();
        changes.sort_by_key(|change| change.kind);
        let mut outputs = Vec::new();
        for (output, change) in &plan.output_changes {
            if change.actions.iter().all(|action| action == "no-op") {
                continue;
            }
            let (old, new) = change.values();
            outputs.push(AttributeChange { path: name(output), old, new, forces_replacement: false });
        }
        let mut notes = Vec::new();
        if plan.errored {
            notes.push("Planning ended with an error, so this plan can’t be applied.".into());
        }
        let mut note = |count: usize, one: &str, many: &str| match count {
            0 => {}
            1 => notes.push(format!("1 {one}")),
            _ => notes.push(format!("{count} {many}")),
        };
        note(
            plan.resource_drift.len(),
            "resource was changed outside of Terraform since the last apply.",
            "resources were changed outside of Terraform since the last apply.",
        );
        note(plan.deferred_changes.len(), "change is put off to a later plan.", "changes are put off to a later plan.");
        if plan.complete == Some(false) && !plan.errored && plan.deferred_changes.is_empty() {
            notes.push("This plan doesn’t do everything. Another one is needed after it.".into());
        }
        let actions: Vec<_> = plan.action_invocations.iter().map(|action| name(&action.address)).collect();
        if !actions.is_empty() {
            notes.push(format!("Applying it runs {}.", actions.join(", ")));
        }
        let has_changes = !changes.is_empty() || !outputs.is_empty() || !actions.is_empty();
        Ok(Self { changes, outputs, actions, notes, can_apply: !plan.errored && plan.applyable.unwrap_or(has_changes) })
    }

    pub fn count(&self, kind: PlanKind) -> usize {
        self.changes.iter().filter(|change| change.kind == kind).count()
    }

    /// The whole plan in one line.
    pub fn summary(&self) -> String {
        let kinds = [
            (PlanKind::Delete, "to delete"),
            (PlanKind::Replace, "to replace"),
            (PlanKind::Other, "with unknown actions"),
            (PlanKind::Forget, "to stop managing"),
            (PlanKind::Update, "to change"),
            (PlanKind::Create, "to create"),
            (PlanKind::Adopt, "to move or import"),
        ];
        let counts = kinds.into_iter().map(|(kind, words)| (self.count(kind), words)).filter(|(count, _)| *count > 0);
        let mut parts: Vec<_> = counts.map(|(count, words)| format!("{count} {words}")).collect();
        match self.outputs.len() {
            0 => {}
            1 => parts.push("1 output changes".into()),
            count => parts.push(format!("{count} outputs change")),
        }
        match self.actions.len() {
            0 => {}
            1 => parts.push("1 action to run".into()),
            count => parts.push(format!("{count} actions to run")),
        }
        match parts.is_empty() {
            // Such as what Terraform has noted about resources that were changed elsewhere.
            true if self.can_apply => "No resource changes, but there is something to apply".into(),
            true => "Nothing changes".into(),
            false => parts.join(", "),
        }
    }

    /// What to tell an agent about the plan. It holds the names of what changes, but no values.
    pub fn message(&self) -> String {
        let mut lines = vec![self.summary()];
        lines.extend(self.notes.iter().cloned());
        let is_told = |change: &&PlannedChange| change.kind != PlanKind::Read;
        let count = self.changes.iter().filter(is_told).count();
        for change in self.changes.iter().filter(is_told).take(SENT_CHANGES) {
            let reason = change.reason.as_ref().map(|reason| format!(" ({reason})")).unwrap_or_default();
            lines.push(format!("{}: {}{reason}", change.kind.title(), change.address));
            let names = change.attributes.iter().take(SENT_ATTRIBUTES).map(|attribute| {
                let forces = if attribute.forces_replacement { " (forces the replacement)" } else { "" };
                format!("{}{forces}", attribute.path)
            });
            let mut names: Vec<_> = names.collect();
            let more = change.attributes.len().saturating_sub(SENT_ATTRIBUTES) + change.left_out;
            if more > 0 {
                names.push(format!("{more} more"));
            }
            if !names.is_empty() {
                lines.push(format!("  attributes: {}", names.join(", ")));
            }
        }
        if count > SENT_CHANGES {
            lines.push(format!("… {} more", count - SENT_CHANGES));
        }
        if !self.outputs.is_empty() {
            let names: Vec<_> = self.outputs.iter().take(SENT_ATTRIBUTES).map(|output| &*output.path).collect();
            let more = if self.outputs.len() > SENT_ATTRIBUTES { ", …" } else { "" };
            lines.push(format!("Outputs: {}{more}", names.join(", ")));
        }
        format!(
            "This is what a saved Terraform plan would do, without the values. Check whether that is what the change to \
             the configuration is meant to do, above all what is deleted or replaced. Don’t apply it.\n{}\n",
            quote(&lines.join("\n"))
        )
    }
}

fn planned(resource: &ResourceChange) -> Option<PlannedChange> {
    let change = &resource.change;
    let actions: Vec<_> = change.actions.iter().map(String::as_str).collect();
    let previous = resource.previous_address.as_ref().filter(|previous| **previous != resource.address);
    let kind = match &actions[..] {
        ["no-op"] | [] if previous.is_some() || change.importing.is_some() => PlanKind::Adopt,
        ["no-op"] | [] => return None,
        ["read"] => PlanKind::Read,
        ["create"] => PlanKind::Create,
        ["update"] => PlanKind::Update,
        ["delete"] => PlanKind::Delete,
        ["forget"] => PlanKind::Forget,
        ["delete", "create"] | ["create", "delete"] => PlanKind::Replace,
        actions if actions.contains(&"delete") => PlanKind::Delete,
        ["forget", "create"] | ["create", "forget"] => PlanKind::Forget,
        _ => PlanKind::Other,
    };
    let mut reasons: Vec<String> = Vec::new();
    reasons.extend(resource.action_reason.as_deref().and_then(reason).map(String::from));
    if resource.deposed.is_some() {
        reasons.push("left over from an earlier replacement".into());
    }
    match &actions[..] {
        ["create", "delete"] => reasons.push("the new one is created first".into()),
        ["forget", "create"] | ["create", "forget"] => reasons.push("a new one is created beside it".into()),
        _ if kind == PlanKind::Other => reasons.push(name(&actions.join(", "))),
        _ => {}
    }
    if let Some(previous) = previous {
        reasons.push(format!("was {}", address(previous)));
    }
    if change.importing.is_some() {
        reasons.push("imported".into());
    }
    let mut attributes =
        if matches!(kind, PlanKind::Update | PlanKind::Replace) { change.attributes() } else { Vec::new() };
    if kind == PlanKind::Replace {
        // Everything that the new one gets from its provider is unknown, which says nothing.
        attributes.retain(|attribute| attribute.forces_replacement || attribute.new != UNKNOWN);
        attributes.sort_by_key(|attribute| !attribute.forces_replacement);
    }
    let left_out = attributes.len().saturating_sub(MAX_ATTRIBUTES);
    attributes.truncate(MAX_ATTRIBUTES);
    let is_data = resource.mode == "data" && !resource.address.contains("data.");
    let address = if is_data { format!("data.{}", address(&resource.address)) } else { address(&resource.address) };
    let reason = (!reasons.is_empty()).then(|| reasons.join(", "));
    Some(PlannedChange { address, kind, reason, attributes, left_out })
}

fn address(address: &str) -> String {
    let address = without_disguises(address);
    cut(&address, LONGEST_ADDRESS)
}

/// New reasons can be added at any time, and are then left out.
fn reason(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "replace_because_tainted" => "marked as tainted",
        "replace_because_cannot_update" => "can’t be changed in place",
        "replace_by_request" => "asked for with -replace",
        "replace_by_triggers" => "triggered by another change",
        "delete_because_no_resource_config" => "not in the configuration any more",
        "delete_because_no_module" => "its module is gone",
        "delete_because_wrong_repetition" => "count or for_each was added or removed",
        "delete_because_count_index" => "count is lower now",
        "delete_because_each_key" => "its key isn’t in for_each any more",
        "delete_because_no_move_target" => "moved to something that isn’t in the configuration",
        _ => return None,
    })
}
