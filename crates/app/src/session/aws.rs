use std::collections::BTreeSet;

use gpui_kit::*;
use thedott_core::services::aws_sign_in::{SignIn, SignInEnd, SignInWarning};
use thedott_core::services::risky_commands::may_reach;
use thedott_core::services::shell_integration::quoted;
use thedott_core::services::{app_paths, cloud_commands, cluster_commands};

use super::Session;
use super::kubernetes::protected_risk;
use crate::settings::Settings;

/// What AWS takes if no profile is chosen.
const DEFAULT: &str = "default";

/// What is known about the sign-in of the profile.
#[derive(Default)]
pub(super) struct Aws {
    sign_in: Option<SignIn>,
    /// What the title bar shows of it, which changes as time passes.
    warning: Option<SignInWarning>,
    looking: Option<Task<()>>,
}

/// The profile of AWS that programs in the shell log in with.
impl Session {
    /// The profile that the shell in front has chosen.
    pub fn aws_profile(&self) -> Option<&str> {
        let environment = self.environment();
        let chosen = [&environment.aws_profile, &environment.aws_default_profile].into_iter();
        chosen.flatten().map(String::as_str).find(|profile| !profile.is_empty())
    }

    /// The other profiles on this Mac, while a command could switch to them.
    pub fn other_aws_profiles(&self, cx: &App) -> Vec<String> {
        if !self.is_on_this_mac() || !self.is_at_prompt(cx) {
            return Vec::new();
        }
        // Without the file there is only the profile from the variable.
        let config = self.environment().aws_config(&app_paths::home());
        let config = config.and_then(|config| std::fs::read_to_string(config).ok()).unwrap_or_default();
        let mut profiles = cloud_commands::aws_profiles(&config);
        profiles.retain(|profile| Some(&**profile) != self.aws_profile());
        profiles
    }

    /// Puts the command that switches to a profile at the prompt.
    pub fn suggest_aws_profile(&mut self, profile: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.suggest(&format!("export AWS_PROFILE={}", quoted(profile)), window, cx);
    }

    /// The sign-in of the profile that the shell has chosen, if it uses IAM Identity Center. On a server that isn’t
    /// looked for.
    pub fn aws_sign_in(&self) -> Option<&SignIn> {
        let profile = self.signed_in_profile()?;
        self.aws.sign_in.as_ref().filter(|sign_in| sign_in.profile == profile && sign_in.end != SignInEnd::NotUsed)
    }

    /// The profile whose sign-in decides whether commands work.
    fn signed_in_profile(&self) -> Option<&str> {
        self.aws_profile().filter(|_| self.connection.is_none() && !self.is_aws_profile_unclear())
    }

    /// Reads the sign-in if it has changed, also by another terminal.
    pub(super) fn look_at_aws_sign_in(&mut self, cx: &mut Context<Self>) {
        let is_looking = self.aws.looking.as_ref().is_some_and(|looking| !looking.is_ready());
        let Some(profile) = self.signed_in_profile().map(String::from).filter(|_| !is_looking) else { return };
        let home = app_paths::home();
        let Some(config) = self.environment().aws_config(&home) else {
            self.aws = Aws::default();
            return;
        };
        let known = self.aws.sign_in.clone();
        self.aws.looking = Some(cx.spawn(async move |this, cx| {
            let looking = cx.background_executor().spawn(async move {
                let is_current = known.is_some_and(|known| known.is_current(&profile, &config));
                (!is_current).then(|| SignIn::read(&profile, &config, &home))
            });
            let changed = looking.await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                let has_changed = changed.is_some();
                if has_changed {
                    this.aws.sign_in = changed;
                }
                let warning = this.aws.sign_in.as_ref().and_then(SignIn::warning);
                if has_changed || warning != this.aws.warning {
                    this.aws.warning = warning;
                    cx.notify();
                }
            });
        }));
    }

    /// Puts the command that signs in to a profile at the prompt. It also finds the session that the profile belongs to.
    pub fn suggest_aws_sign_in(&mut self, profile: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.suggest(&format!("aws sso login --profile {}", quoted(profile)), window, cx);
    }

    /// Whether something else may count than the chosen profile.
    fn is_aws_profile_unclear(&self) -> bool {
        let environment = self.environment();
        let (profile, other) = (environment.aws_profile.as_deref(), environment.aws_default_profile.as_deref());
        let is_set = |profile: Option<&str>| profile.is_some_and(|profile| !profile.is_empty());
        // Not every program prefers the same one.
        environment.has_aws_key || is_set(profile) && is_set(other) && profile != other
    }

    fn protected_profiles(&self, cx: &App) -> BTreeSet<String> {
        Settings::get(cx).protected_profiles.get(&self.computer_name()).cloned().unwrap_or_default()
    }

    pub fn is_profile_protected(&self, profile: &str, cx: &App) -> bool {
        let profiles = Settings::get(cx).protected_profiles.get(&self.computer_name());
        profiles.is_some_and(|profiles| profiles.contains(profile))
    }

    pub fn protect_profile(&self, profile: &str, is_protected: bool, cx: &mut App) {
        let computer = self.computer_name();
        Settings::update(cx, |settings| {
            let profiles = settings.protected_profiles.entry(computer.clone()).or_default();
            if is_protected {
                profiles.insert(profile.into());
            } else {
                profiles.remove(profile);
            }
            if profiles.is_empty() {
                settings.protected_profiles.remove(&computer);
            }
        });
    }

    /// The risk for a protected profile and its name, if that is known.
    pub(super) fn protected_aws_risk(&self, command: &str, cx: &App) -> Option<(&'static str, Option<String>)> {
        let is_known = self.environment().aws_profile.is_some() && !self.is_aws_profile_unclear();
        let current = is_known.then(|| Some(self.aws_profile().unwrap_or(DEFAULT)));
        protected_risk(&cloud_commands::aws_risks(command), &self.protected_profiles(cx), current)
    }

    /// Whether Return would ask about this command, or at least look for the cluster first.
    pub fn may_ask_before(&self, command: &str, cx: &App) -> bool {
        self.is_protected(cx)
            || may_reach(&cluster_commands::risks(command), &self.protected_contexts(cx))
            || self.protected_aws_risk(command, cx).is_some()
    }
}
