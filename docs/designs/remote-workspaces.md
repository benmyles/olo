# Remote workspaces: a workspace that is another computer

A prototype, built on [remote windows](remote-windows.md). A workspace can
belong to another computer: what a person starts there runs on that
computer, and its windows show among their own, drawn here. BeOS had one
computer per desktop. Olo keeps one desktop and lets each workspace say which
computer it is.

## What the person sees

- **Choosing the computer.** A workspace's menu in Deskbar (right-click its
  heading) has **Computer ▸**: This Computer, the computers named in
  `~/.ssh/config` and those used before, and **Other Computer…**, which asks
  for a name as ssh takes it (`me@build.example.com`). Choosing one adds a
  workspace for that computer after the last and shows it (or shows the one
  it has already), so the workspace the person was on stays theirs; This
  Computer gives a workspace back. The computer must let the person sign in
  without a password, and needs Olo's programs in `~/olo-host`, of the same
  build as the laptop's.
- **Setting the computer up.** Where `~/olo-host` is missing, the heading
  says Not set up and the Computer menu offers **Set Up Olo on build…**.
  Where it holds another build, the heading says Needs updating and the menu
  offers **Update Olo on build…**. When such a workspace shows, an alert
  says so by itself, once each time it's found so, and the menu opens it
  again. Its Set Up or Update copies the laptop's package there over ssh,
  with the progress in the alert and on the heading (40% set up), and
  **Stop Setting Up** in both; it closes once the computer is connected,
  or says why the copy failed and offers Try Again. The old
  `~/olo-host` goes only once the new one is whole. If programs still run
  from it, it's kept as `~/.olo-host-old` until the next update, because they
  read its files as they go. Those programs keep running, but the laptop
  can't show them again.
- **The heading** says the workspace's number and the computer's short name
  (`3: build`), and how the connection is while it isn't up
  (Connecting…, Reconnecting…).
- **What follows the workspace's computer:** the Applications and Other
  Applications menus, Find, Home, the running programs under the heading,
  the widgets that measure the computer (CPU, memory, disk, network, GPU and
  temperature; their tip says "On build"), the command palette's
  applications, and the desktop.
- **The desktop** shows the computer's disk (named for the computer), its
  Home, and what its `~/Desktop` holds. Double-clicking opens them there: a
  folder in its Tracker, a file with what that computer opens it with. Its
  menu has New Window and Open in Terminal, both there, and Change
  Background, which is the laptop's. The icons stay on the grid, and nothing
  is dragged to or from them yet. The Trash isn't shown: it's the laptop's.
- **The command palette** offers the computer's applications, each started
  there ("On build" under its name). Preferences stays, being the laptop's.
  The laptop's other applications, its files and the paths typed or copied
  aren't offered.
- **Programs started by the computer's programs**, such as Tracker's Open in
  Terminal or a document opened from its folder, run there and show here as
  well.
- **What stays the laptop's:** battery, Wi-Fi, sound, brightness, Lock
  Screen, Sleep, Log Out, Restart and Shut Down, the keyboard's shortcuts and
  the clipboard (copied across both ways, as remote windows do).
- **Programs left running.** A program on the computer whose window was
  closed here, or whose viewer ended, stays running there and is listed
  dimmed under the heading. Clicking it opens it again; its menu has Reopen
  and Close.
- **Moved windows.** A window keeps running where it started when it's
  moved to another workspace. Its row says where (`StyledEdit · build`), and
  its tab has a small screen before the title, as every window of another
  computer's has.
- **Notifications** from programs on the computer reach the person on any
  workspace, titled with the computer's name ("Backup on build").
- **A lost connection** leaves the workspace as it is, its heading saying
  Reconnecting…, and its menus unavailable. Nothing it starts falls back to
  running on the laptop. Tries come after 1, 2, 5, 10, 30 and 60 seconds,
  then every minute.

## How it works

| Piece | Where | Does |
|---|---|---|
| The workspace's computer | `olo_protocol::far`, `Settings.workspace_hosts`, `Request::SetWorkspaceHost` | app_server keeps it per display and workspace, and says it in `DisplayWorkspace.host` |
| Starting there | app_server `workspace_host.rs` | Find and Activity Monitor's shortcut on such a workspace run `olo-remote --tell HOST PROGRAM` |
| The mark | `WindowInfo.host`, `shell/deco.rs` | a window tagged `remote:HOST` (`xdg_toplevel_tag`) is drawn with the screen glyph |
| Following | `olo-remote HOST --follow`, `apps/remote/src/following.rs` | one ssh connection to `olo-outside --follow`, kept up, lines of JSON (`olo_system::far::{Ask, Say}`) |
| The far end | `apps/remote/src/bin/olo-outside/follow.rs`, `notes.rs` | the computer's programs, those left running, readings each second while asked, and its notifications (it takes `org.freedesktop.Notifications` when nobody has it) |
| Deskbar | `apps/deskbar/src/far.rs`, `computer.rs`, `widgets.rs` | one follower per computer some workspace names, the menus and rows of the workspace shown, the widgets' readings |
| What's known, on disk | `olo_protocol::far::{Described, described}`, `~/.cache/olo/computers/HOST.json` | the follower writes the computer's applications, Home and desktop folder as they change; the palette and the desktop read them, and open no connection of their own |
| Each display's computer | `olo_kit_base::workspaces::{host_showing, on_hosts_changed}` | the desktop learns its workspace's computer from app_server's events |
| Opening a file there | `olo-remote HOST --open PATH`, `olo-outside --plan PATH` | asks the computer what opens the file, then runs that as any program |
| Programs a program starts | `olo_xdg::start_elsewhere`, `ToViewer::Start` | a program shown here from another computer hands what it starts to its viewer, which runs `olo-remote --tell HOST …` for it |
| Builds | `apps/remote/pack.sh`, `olo-host/BUILD`, `Say::Hello`, `following::package` | the far end says its build first; a follower whose package (`target/olo-host.tar.gz`, `share/olo/olo-host.tar.gz` or `OLO_HOST_PACKAGE`) has another goes no further |
| Setting up | `Ask::SetUp`, `following::set_up` | the follower sends the package over ssh to a script there that unpacks it beside `~/olo-host` and swaps it in |

Nothing is polled: the follower says what changed, and Deskbar asks for
readings only while a widget shows them.

## Not yet

- Words: the new words are in English only, not yet in `data/words`.
- Olo's own ssh. The prototype uses the system's `ssh`, and setting up runs
  `sh`, `tar`, `mktemp` and `uname` on the computer, because nothing of
  Olo's is there yet.
- A package in Olo's releases: the package is made by `pack.sh` from a build
  folder, and for x86-64 computers only.
- Sound, dragging files between computers, and the palette's file search on
  another computer.
- A program in the computer's Terminal that starts a program with a window
  isn't shown yet: only those that Olo's programs start are.

## Trying it

`target/debug/olo-screen start NAME` starts an Agent Screen running the
tree's build (the `olo-session` beside it), and `target/debug/olo-screen`
opens Agent Screens, where Take Control lets a person use it. A screen
copies the person's settings but not their workspaces' computers
(`screen_settings`): it's given one from its heading's menu, as above.
