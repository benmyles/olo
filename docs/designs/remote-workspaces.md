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
  for a name as ssh takes it (`me@build.example.com`). The computer must let
  the person sign in without a password and have Olo's programs in
  `~/olo-host` (`apps/remote/pack.sh` makes them).
- **The heading** says the workspace's number and the computer's short name
  (`3: build`), and how the connection is while it isn't up
  (Connecting…, Reconnecting…).
- **What follows the workspace's computer:** the Applications and Other
  Applications menus, Find, Home, the running programs under the heading,
  and the CPU and memory widgets (their tip says "On build").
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

Nothing is polled: the follower says what changed, and Deskbar asks for
readings only while a widget shows them.

## Not yet

- Tracker's desktop icons, the command palette and a new Terminal still
  follow the laptop.
- Words: the new words are in English only, not yet in `data/words`.
- Olo's own ssh (the system's `ssh` is the prototype's), and setting up a
  computer from Olo (copying `~/olo-host` there).
- Disk readings, sound, and dragging files between computers.

## Trying it

`target/debug/olo-screen start NAME` starts an Agent Screen running the
tree's build (the `olo-session` beside it), and `target/debug/olo-screen`
opens Agent Screens, where Take Control lets a person use it. A screen
copies the person's settings but not their workspaces' computers
(`screen_settings`): it's given one from its heading's menu, as above.
