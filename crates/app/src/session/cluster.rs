use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::future::{Either, select};
use futures::stream;
use gpui_kit::*;
use thedott_core::services::cluster::Cluster;
use thedott_core::services::kubectl::{Context as ClusterContext, Glance, Kubectl};

use super::{Session, SessionEvent};

const INTERVAL: Duration = Duration::from_secs(10);
/// A big cluster isn’t kept busy for more than one part in this many of the time.
const REST: u32 = 5;

/// How many other clusters are looked at together.
const AT_ONCE: usize = 4;
/// More of them would only be asked for nothing.
const MAX_OTHERS: usize = 30;

/// What is looked at. It is only for this view and doesn’t change the kubeconfig.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The namespace that commands use without options.
    Usual,
    Namespace(String),
    All,
}

/// Keeps looking at the cluster that the shell works with, as long as that is on screen and nothing goes wrong.
pub struct ClusterMonitor {
    kubectl: Kubectl,
    scope: Scope,
    context: Option<ClusterContext>,
    cluster: Option<Cluster>,
    /// All that the user may choose from, once they are known.
    namespaces: Vec<String>,
    /// The one they belong to.
    listed: Option<String>,
    others: Others,
    error: Option<String>,
    is_looking: bool,
    /// It isn’t asked again after an error until the user wants that.
    is_stopped: bool,
    last_look: Instant,
    last_drawn: Instant,
    /// Rests until it is drawn again.
    is_resting: bool,
    wake: UnboundedSender<()>,
    _looking: Task<()>,
}

/// What is known about another cluster.
pub enum GlanceState {
    Looking,
    Found(Glance),
    Failed(String),
}

/// The clusters that the shell doesn’t work with at the moment.
#[derive(Default)]
struct Others {
    contexts: Vec<ClusterContext>,
    /// How many there are beyond those.
    left_out: usize,
    last_look: Option<SystemTime>,
    is_shown: bool,
    /// By the names of the contexts.
    glances: HashMap<String, GlanceState>,
    is_cancelled: Arc<AtomicBool>,
    looking: Option<Task<()>>,
}

impl Drop for Others {
    fn drop(&mut self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
    }
}

/// What a look has found. The namespaces are only listed once for each context.
struct Found {
    context: Option<ClusterContext>,
    others: Vec<ClusterContext>,
    cluster: Option<Cluster>,
    namespaces: Option<Vec<String>>,
    error: Option<String>,
}

impl ClusterMonitor {
    fn new(kubectl: Kubectl, cx: &mut Context<Self>) -> Self {
        let (wake, woken) = unbounded();
        cx.on_release(|this, _| this.kubectl.is_cancelled.store(true, Ordering::Relaxed)).detach();
        Self {
            kubectl,
            scope: Scope::Usual,
            context: None,
            cluster: None,
            namespaces: Vec::new(),
            listed: None,
            others: Others::default(),
            error: None,
            is_looking: true,
            is_stopped: false,
            last_look: Instant::now(),
            last_drawn: Instant::now(),
            is_resting: false,
            wake,
            _looking: cx.spawn(async move |this, cx| {
                // An error means that it isn’t shown any more.
                let _ = Self::keep_looking(this, woken, cx).await;
            }),
        }
    }

    /// One look at a time, however often the user changes what to look at.
    async fn keep_looking(
        this: WeakEntity<Self>,
        mut woken: UnboundedReceiver<()>,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<()> {
        loop {
            // One look answers everything that was asked for before it.
            while woken.try_recv().is_ok() {}
            let (kubectl, scope, known) = this.update(cx, |this, cx| {
                this.is_looking = true;
                cx.notify();
                (this.kubectl.clone(), this.scope.clone(), this.listed.clone())
            })?;
            let started = Instant::now();
            let looking = cx.background_executor().spawn({
                let (kubectl, scope) = (kubectl.clone(), scope.clone());
                async move { look(&kubectl, &scope, known.as_deref()) }
            });
            let found = looking.await;
            let rest = INTERVAL.max(started.elapsed() * REST);
            let mut must_wait = this.update(cx, |this, cx| {
                this.is_looking = false;
                this.last_look = Instant::now();
                cx.notify();
                // Otherwise it is about something else by now, and a new look has been asked for.
                if Arc::ptr_eq(&this.kubectl.is_cancelled, &kubectl.is_cancelled) {
                    this.set(found);
                }
                this.is_stopped
            })?;
            loop {
                if must_wait {
                    if woken.next().await.is_none() {
                        return Ok(());
                    }
                    break;
                }
                let timer = cx.background_executor().timer(rest);
                if let Either::Right(_) = select(timer, woken.next()).await {
                    break;
                }
                // Drawing follows each look, so if that hasn’t happened, it is out of sight.
                must_wait = this.update(cx, |this, _| {
                    this.is_resting = this.last_drawn < this.last_look;
                    this.is_resting
                })?;
                if !must_wait {
                    break;
                }
            }
        }
    }

    fn set(&mut self, found: Found) {
        let name = |context: &Option<ClusterContext>| context.as_ref().map(|context| context.name.clone());
        if name(&self.context) != name(&found.context) {
            // A namespace of one cluster says nothing about another.
            if self.context.is_some() && matches!(self.scope, Scope::Namespace(_)) {
                self.scope = Scope::Usual;
            }
            self.cluster = None;
            self.namespaces.clear();
            self.listed = None;
        }
        self.context = found.context;
        self.others.contexts = found.others;
        self.others.left_out = self.others.contexts.len().saturating_sub(MAX_OTHERS);
        self.others.contexts.truncate(MAX_OTHERS);
        // After an error, what was there before is still worth something.
        if found.cluster.is_some() {
            self.cluster = found.cluster;
        }
        if let Some(namespaces) = found.namespaces {
            self.namespaces = namespaces;
            self.listed = name(&self.context);
        }
        self.is_stopped = found.error.is_some();
        self.error = found.error;
    }

    fn look_now(&mut self, cx: &mut Context<Self>) {
        (self.is_looking, self.is_stopped, self.is_resting, self.error) = (true, false, false, None);
        // Fails only while it is closed.
        let _ = self.wake.unbounded_send(());
        cx.notify();
    }

    /// Looks again, also after an error.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.is_looking {
            self.look_now(cx);
        }
    }

    /// Looks as soon as possible, because something has just been changed.
    pub(super) fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.is_looking {
            // Fails only while it is closed.
            let _ = self.wake.unbounded_send(());
        } else {
            self.look_now(cx);
        }
    }

    /// Follows the shell to another kubeconfig.
    fn use_kubectl(&mut self, kubectl: Kubectl, cx: &mut Context<Self>) {
        let (now, before) = (&kubectl.environment, &self.kubectl.environment);
        let is_same = (&now.kubeconfig, &now.aws_profile, &now.aws_default_profile, &now.path)
            == (&before.kubeconfig, &before.aws_profile, &before.aws_default_profile, &before.path)
            && (now.directory == before.directory || !now.depends_on_directory());
        if !is_same {
            self.kubectl.is_cancelled.store(true, Ordering::Relaxed);
            (self.kubectl, self.scope) = (kubectl, Scope::Usual);
            (self.context, self.cluster, self.listed) = (None, None, None);
            self.namespaces.clear();
            let is_shown = std::mem::take(&mut self.others).is_shown;
            self.others.is_shown = is_shown;
            self.look_now(cx);
        }
    }

    pub fn toggle_others(&mut self, cx: &mut Context<Self>) {
        self.others.is_shown = !self.others.is_shown;
        cx.notify();
    }

    /// Looks once for what is broken in the other clusters. That may log in to each of them.
    pub fn look_at_others(&mut self, cx: &mut Context<Self>) {
        let contexts = self.others.contexts.clone();
        self.others.last_look = Some(SystemTime::now());
        self.others.glances = contexts.iter().map(|context| (context.name.clone(), GlanceState::Looking)).collect();
        let kubectl = Kubectl { is_cancelled: self.others.is_cancelled.clone(), ..self.kubectl.clone() };
        self.others.looking = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let glances = contexts.into_iter().map(|context| {
                let kubectl = kubectl.clone();
                let glance = async move { (kubectl.glance(&context), context.name) };
                executor.spawn(glance)
            });
            let mut glances = stream::iter(glances).buffer_unordered(AT_ONCE);
            while let Some((glance, name)) = glances.next().await {
                let state = glance.map_or_else(|error| GlanceState::Failed(error.to_string()), GlanceState::Found);
                let updated = this.update(cx, |this, cx| {
                    this.others.glances.insert(name, state);
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    pub fn has_others(&self) -> bool {
        !self.others.contexts.is_empty()
    }

    /// The other clusters with what was found there, once the user wants to see them.
    pub fn others(&self) -> Option<impl Iterator<Item = (&ClusterContext, Option<&GlanceState>)>> {
        let glances = &self.others.glances;
        let others = self.others.contexts.iter().map(|context| (context, glances.get(&context.name)));
        self.others.is_shown.then_some(others)
    }

    pub fn others_left_out(&self) -> usize {
        self.others.left_out
    }

    pub fn last_look_at_others(&self) -> Option<SystemTime> {
        self.others.last_look
    }

    pub fn is_looking_at_others(&self) -> bool {
        self.others.looking.as_ref().is_some_and(|looking| !looking.is_ready())
    }

    pub fn show_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.kubectl.is_cancelled.store(true, Ordering::Relaxed);
            self.kubectl.is_cancelled = Arc::default();
            self.scope = scope;
            self.cluster = None;
            self.look_now(cx);
        }
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn context(&self) -> Option<&ClusterContext> {
        self.context.as_ref()
    }

    pub fn cluster(&self) -> Option<&Cluster> {
        self.cluster.as_ref()
    }

    pub fn namespaces(&self) -> &[String] {
        &self.namespaces
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_looking(&self) -> bool {
        self.is_looking
    }

    /// Whether it is the same cluster as in the shell. Some shells don’t tell.
    pub fn is_certain(&self) -> bool {
        self.kubectl.environment.is_known()
    }

    /// Has to be called whenever it is drawn, or it stops looking.
    pub fn mark_drawn(&mut self) {
        self.last_drawn = Instant::now();
        if std::mem::take(&mut self.is_resting) {
            // Fails only while it is closed.
            let _ = self.wake.unbounded_send(());
        }
    }
}

/// Reads the kubeconfig each time, because the user may switch to another cluster at any time.
fn look(kubectl: &Kubectl, scope: &Scope, listed: Option<&str>) -> Found {
    let mut found = Found { context: None, others: Vec::new(), cluster: None, namespaces: None, error: None };
    match kubectl.contexts() {
        Ok(contexts) => (found.context, found.others) = (contexts.current, contexts.others),
        Err(error) => found.error = Some(error.to_string()),
    }
    let Some(current) = &found.context else { return found };
    let is_listed = listed == Some(&current.name);
    let namespace = match scope {
        Scope::Namespace(name) if is_listed => Some(name.as_str()),
        Scope::All => None,
        Scope::Usual | Scope::Namespace(_) => Some(current.namespace.as_deref().unwrap_or("default")),
    };
    match kubectl.look(&current.name, namespace) {
        Ok(cluster) => found.cluster = Some(cluster),
        Err(error) => {
            found.error = Some(error.to_string());
            return found;
        }
    }
    if !is_listed {
        // Without the right to see them, the user still has the usual one and all of them to choose from.
        found.namespaces = Some(kubectl.namespaces(&current.name).unwrap_or_default());
    }
    found
}

impl Session {
    pub fn cluster(&self) -> Option<&Entity<ClusterMonitor>> {
        self.cluster.as_ref()
    }

    /// Shows how the cluster that the shell works with is doing, or hides it.
    pub fn toggle_cluster(&mut self, cx: &mut Context<Self>) {
        if self.cluster.take().is_none() {
            self.close_panes(cx);
            let Some(kubectl) = self.kubectl() else { return };
            let cluster = cx.new(|cx| ClusterMonitor::new(kubectl, cx));
            cx.observe(&cluster, |_, _, cx| cx.notify()).detach();
            self.cluster = Some(cluster);
        }
        cx.notify();
    }

    /// Follows the shell once it is at its prompt again.
    pub(super) fn update_cluster(&mut self, cx: &mut Context<Self>) {
        if let Some((cluster, kubectl)) = self.cluster.as_ref().zip(self.kubectl()) {
            cluster.update(cx, |cluster, cx| cluster.use_kubectl(kubectl, cx));
        }
    }

    pub fn send_problem(&self, message: String, cx: &mut Context<Self>) {
        cx.emit(SessionEvent::Send(message));
    }
}
