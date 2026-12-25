use serde::{Deserialize, Serialize};

/// A named group of saved hosts in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFolder {
    pub name: String,
    #[serde(default)]
    pub is_collapsed: bool,
}
