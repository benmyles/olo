//! Workspaces that belong to other computers, and the windows of programs
//! that run on one (`olo_protocol::far`; docs/designs/remote-workspaces.md).
//! A window stays its program's wherever it is moved: only what is started
//! on a workspace goes by the workspace.

use olo_protocol::far::{self, WorkspaceHost};
use smithay::{
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
    wayland::{compositor, xdg_toplevel_tag::XdgToplevelTagSurfaceData},
};

use crate::{
    desktop::display_key,
    shell::WindowElement,
    state::{AnvilState, Backend},
};

/// The computer `window`'s program says it runs on, if it isn't this one.
pub(crate) fn runs_on(window: &WindowElement) -> Option<String> {
    let surface = window.wl_surface()?;
    compositor::with_states(&surface, |s| s.data_map.get::<XdgToplevelTagSurfaceData>()?.tag().as_deref().and_then(far::tagged).map(str::to_owned))
}

impl<B: Backend + 'static> AnvilState<B> {
    /// The computer that `output`'s workspace belongs to; None is this one.
    pub(crate) fn workspace_host(&self, output: &Output, workspace: u32) -> Option<&str> {
        far::host_of(&self.settings.workspace_hosts, workspace, &display_key(output))
    }

    pub(crate) fn set_workspace_host(&mut self, host: Option<String>, workspace: Option<u32>, output: Option<&str>) -> Result<(), String> {
        if self.rescue.is_some() {
            return Err("not in Olo Rescue".into());
        }
        let output = match output {
            Some(name) => self.space.outputs().find(|o| o.name() == name).cloned().ok_or_else(|| format!("no display {name:?}"))?,
            None => self.active_output().ok_or("no display")?,
        };
        let workspace = workspace.unwrap_or_else(|| self.showing(&output));
        if workspace >= self.settings.workspace_count.max(1) {
            return Err(format!("no workspace {workspace}"));
        }
        if let Some(host) = host.as_deref().filter(|h| !far::valid_host(h)) {
            return Err(format!("{host:?} isn't a computer's name"));
        }
        if self.workspace_host(&output, workspace) == host.as_deref() {
            return Ok(());
        }
        let display = display_key(&output);
        let hosts = &mut self.settings.workspace_hosts;
        hosts.retain(|h| !(h.workspace == workspace && h.display == display));
        hosts.extend(host.map(|host| WorkspaceHost { workspace, display, host }));
        self.settings_changed();
        self.tell_workspaces();
        Ok(())
    }

    /// Shows `output`'s workspace of `host`: the one it has, else a new one
    /// after the last, so the workspace the person was on stays theirs.
    pub(crate) fn open_workspace_on(&mut self, host: String, output: Option<&str>) -> Result<(), String> {
        if self.rescue.is_some() {
            return Err("not in Olo Rescue".into());
        }
        if !far::valid_host(&host) {
            return Err(format!("{host:?} isn't a computer's name"));
        }
        let output = match output {
            Some(name) => self.space.outputs().find(|o| o.name() == name).cloned().ok_or_else(|| format!("no display {name:?}"))?,
            None => self.active_output().ok_or("no display")?,
        };
        let display = display_key(&output);
        let count = self.settings.workspace_count.max(1);
        let had = self.settings.workspace_hosts.iter().find(|h| h.host == host && h.display == display && h.workspace < count).map(|h| h.workspace);
        let workspace = match had {
            Some(workspace) => workspace,
            None => {
                let mut settings = self.settings.clone();
                settings.workspace_count = count + 1;
                self.set_settings(settings);
                self.set_workspace_host(Some(host), Some(count), Some(&output.name()))?;
                count
            }
        };
        self.switch_workspace_on(&output, workspace);
        Ok(())
    }

    /// The tab of a window whose program runs elsewhere has a mark for it.
    pub(crate) fn mark_remote(&mut self, toplevel: &XdgToplevel) {
        if let Some(w) = self.all_windows().into_iter().find(|w| w.0.toplevel().is_some_and(|t| t.xdg_toplevel() == toplevel)) {
            w.decoration().remote = runs_on(&w).is_some();
        }
    }

    /// Brings back the window of one of Olo's programs that `is` it, if it
    /// runs on the computer whose workspace this is; else starts it there.
    pub(crate) fn show_or_start(&mut self, is: impl Fn(&WindowElement) -> bool, program: &str, args: &[&str]) {
        let host = self.active_output().and_then(|o| self.workspace_host(&o, self.showing(&o)).map(str::to_owned));
        if let Some(w) = self.all_windows().into_iter().find(|w| is(w) && runs_on(w) == host) {
            return self.restore(&w);
        }
        match &host {
            Some(host) => self.spawn_program("olo-remote", &[&["--tell", host, program], args].concat()),
            None => self.spawn_program(program, args),
        }
    }
}
