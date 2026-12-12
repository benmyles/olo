# Shelf

The Shelf is an optional row of application icons along an edge of the
screen, for starting apps and switching between them, as macOS's Dock
and ChromeOS's shelf are. It is off until it is turned on in
Preferences ▸ Shelf. HACKING.md ("Shelf") has how it is built
(`apps/shelf`).

## Beside Deskbar

BeOS had no dock. Its Deskbar holds three things: the app menu, the
list of running apps with their windows, and the tray. Olo's Deskbar
does the same, and it can sit in a corner, fold away at the top right,
or run as a row along the top or bottom edge (`deskbar::Spot`). macOS
splits the same jobs between the menu bar (menus, tray, clock) and the
Dock (apps, running or kept).

With the Shelf on, Deskbar keeps the Olo menu, the tray, the clock and
the workspaces, wherever it is. One way to set them up is macOS's:
Deskbar as a row along the top (`Spot::Top`) and the Shelf along the
bottom. Deskbar has one setting for the Shelf, "List running
applications" (`list_apps`, on by default). Turned off, it empties a
row's middle, and a column in a corner keeps only its tile, tray and
widgets, so the Shelf is the only list of apps. It is the one change to
how Deskbar behaves (its settings in `olo_protocol` and its pane in
Preferences).

## What it shows

From left to right (top to bottom on a side):

1. **Kept apps**, in the order the person put them, with any spacers
   the person put among them.
2. A thin separator, then **running apps that aren't kept**, in the
   order they started.
3. A separator, the **kept folders**, then the **Trash**: empty or full
   as the Trash's folder is (`trash-empty`, `trash-full`), watched with
   inotify.

Each icon:

- **Running:** a small dot under the icon in primary ink. The dot is
  never green, because green means health elsewhere in Olo.
- **Unread:** when any of the app's windows has `unread` set (the flag
  behind Deskbar's red dot), the same red dot sits on the icon's top
  right corner.
- **All windows minimized:** the running dot is drawn in secondary ink.
- **Hover:** the app's name in a tip above the icon (beside it, on the
  screen's side, on a side edge), as Deskbar's tips look.
- **Starting:** from the click until the app's first window appears in
  the window list, the running dot under the icon pulses, brightening
  and dimming once a second. When the window shows, it stays lit as the
  running dot. The icon itself stays at full strength, since elsewhere in
  Olo a faded icon means disabled, broken or hidden. After ten seconds
  with no window the dot goes.

## What it does

| Action | Result |
|---|---|
| Click a kept app that isn't running | Starts it, as Deskbar's menu does: a desktop entry through `olo_protocol::launch`, one of Olo's own apps by its program. |
| Click a running app | Brings all its windows forward (`Request::ActivateAll`). Windows on another workspace switch to it first. |
| Click the app that is already in front | Nothing, as on macOS. If the app has no windows, it opens a new one. |
| Middle-click, or Ctrl-click | Opens another window of the app, as Deskbar's New Window does. |
| Right-click | A menu: the app's windows by title (choosing one activates it), New Window, Keep on Shelf or Remove from Shelf, Open in Tracker, the Shelf's own menu, then Quit. On the separator or the panel's ends, the Shelf's own menu alone. |
| Quit | Asks each of the app's windows to close (`Request::Close`). The app can still ask to save. |
| Drag a Shelf icon | Reorders the kept apps, or the kept folders. Dragged off the Shelf, the icon follows the pointer (a drag of the system's, with the icon's picture under the pointer); let go anywhere off the Shelf, or on the Trash, a kept app or folder is removed. Dropped back on the Shelf, it goes where it is let go. |
| Drag an app in | An installed app's own `.desktop` file, dragged from Tracker, is kept at the drop point as that app. Another launcher is kept by its file and shows as Tracker shows it ([#21](https://github.com/benmyles/olo/pull/21)): by the file's name and the application icon until Olo can vouch for what it runs, and a click shows what it runs and asks first. An AppImage in `~/AppImages` is kept and runs as Deskbar's menu runs it. A running AppImage can also be kept from its icon's menu, by the desktop entry Olo keeps for it. |
| Drag a folder in | It is kept among the folders, at the drop point. |
| Drop files on an icon | Opens them with that app (`olo_xdg::open::open_with`). The icon highlights only when Open With offers the app for every one of the files. |
| Drop files on the Trash | Tracker moves them to the Trash (`olo-tracker --trash PATH…`), with its progress, its Undo and its word on what it couldn't move. |
| Click a kept folder | A menu of its 20 newest files (hidden ones left out), newest first, each with its kind's icon; choosing one opens it. Open in Tracker after them. |
| Click the Trash | Opens it in Tracker. Its menu has Open and Empty Trash, which Tracker asks about over its window of the Trash (`olo-tracker --empty-trash`). |

## Placement and size

- **Panel:** the icons sit on a panel in Deskbar's fill with its edge
  line and rounded corners, floating a few points from its edge,
  centred, as long as its icons. app_server has no background blur, so
  it is opaque.
- **Edges:** the bottom (the default), the left or the right: Position
  on Screen in the Shelf's menu, or Preferences ▸ Shelf. The layout is
  worked out as if along the bottom and turned onto a side's surface
  (`layout::Turn`), so the drawing and the pointer agree on every edge.
  Changing the edge opens the Shelf again along the new one.
- **Surface:** a layer-shell window (`WindowOptions::layer("shelf",
  LayerShellLayer::Top, anchor)`) anchored to its edge and both ends of
  it, as deep as a magnified icon. Only the panel and the magnified
  icons take the pointer (an input region), so the clear part beside the
  panel passes clicks to the windows under it. The surface never
  resizes as the panel grows or icons swell.
- **Room for windows:** the Shelf sets an exclusive zone of the panel's
  height and its gap, not the surface's. app_server's `usable_area`
  subtracts exclusive zones, so zoomed and tiled windows stop above the
  panel in every tiling layout. When the Shelf takes room, or moves to
  another edge, app_server moves the floating windows its new strip
  covers clear of it, as it does for Deskbar; when it comes back where
  it was (restarted, or shown again after hiding), nothing moves. The
  Shelf asks for its strip only once it knows what it shows, so the
  first strip is the one its icons, fitted to the edge, need.
  Tracker's desktop lays its icons out clear of the strip, so Deskbar,
  pushed along by the Shelf on the right, doesn't cover them. Magnified
  icons rise over windows, as on macOS.
- **Fullscreen:** app_server draws only a fullscreen window and the
  windows in front of it (`render.rs`, `shown_fullscreen`), so no layer
  surface shows over a fullscreen video.
- **Icon size:** 48 points by default, adjustable from 32 to 64. With
  too many apps for the screen's width, icons shrink to fit, down to 24
  points.
- **Magnification:** on by default, icons swelling under the pointer
  and easing back to their size round it. The right-click menu's
  Magnification submenu sets how much: Off, Small (a third bigger),
  Medium (two thirds: 48 points to 80, the default) or Large (four
  thirds: 48 to 112), at most 128 points.
- **Hiding automatically:** off by default. When it is on, the Shelf
  keeps no room from windows (no exclusive zone) and slides off its
  edge. It comes back the moment the pointer reaches the edge by the
  panel, and slides away 0.25 s after the pointer leaves it
  (`hide_after_ms`). While hidden, only a one-point strip along the
  edge by the panel takes the pointer. The slide's speed is
  Off, Fast (the default, 0.12 s), Normal or Slow, chosen from the
  right-click menu and kept in `shelf.json`.
- **Icons:** found with `olo_xdg::find_icon` at the device size and
  drawn with `icons::paint`, one texture pixel to one device pixel, and
  kept per scale.
- **Displays:** one Shelf, on the main display when it starts. Every
  other display has a clear strip one point deep along the same edge
  (`catch::Catcher`); the pointer pushed against it for 0.3 s moves the
  Shelf there, as on macOS. When that display goes, the Shelf goes back
  to the main one. An edge shared with another display in its middle,
  where the Shelf sits, doesn't count: the pointer passes through it to
  the next display, and the Shelf there would sit between the two. So the
  Shelf on the right of two displays side by side is on the right-hand
  one. A display that meets only part of an edge (a built-in screen
  below one end of an external one) leaves the edge open.

## Where its information comes from

- **Windows:** app_server's socket (`$OLO_SOCKET`), as Deskbar uses it:
  `ListWindows` once, then `Subscribe` for `WindowsChanged` events. The
  Shelf never polls. When app_server restarts, the Shelf connects again
  and asks for the list again.
- **Which app a window belongs to:** its `app_id`, matched as Deskbar
  matches it. Olo's own apps come from `olo_xdg::apps::our_app`, other
  apps from `desktop_entry::find_among` over `all_cached()`, and Chrome's
  web apps through `apps::window_app_id`. A window with no match gets
  the generic application icon and the name `apps::app_name` gives it.
  The Shelf leaves its own windows out (the question a launcher asks
  first).
- **Kept apps and folders:** `~/.config/olo/shelf.json`
  (`olo_xdg::config_dir()`): a list of desktop entry ids, Olo app
  programs and the paths of kept launchers and AppImages, a list of
  folders, and the Shelf's own settings. The file is
  the Shelf's own, out of app_server's `Settings`, so an app that is off
  adds nothing to app_server's protocol. The Shelf and Preferences ▸
  Shelf both write it and both follow it as it changes.
- **The first start:** with no `shelf.json`, the Shelf keeps Tracker,
  Terminal, Chrome, Mail, Calendar, To-Do and Preferences, each only if
  it is installed.
- **Starting at login:** `~/.config/autostart/olo-shelf.desktop`. Olo's
  session starts login items (`crates/session/src/autostart.rs`) and
  passes them `OLO_SOCKET`, so this needs no change to the session. The
  login item follows Show the Shelf: a Shelf that is on starts at login,
  and one that is off doesn't. There is no separate Start at Login
  setting.

## Olo's rules it keeps

- **Nothing at rest.** The Shelf wakes only for window events, the
  pointer and drags. It runs no timers while idle, and animations run
  only while something moves.
- **Pixel-perfect** in light, dark and night at 1×, 1.5× and 2× (and
  1.25× and 1.75×, since icon drawing depends on the scale): colours
  from the palette, spacing from `metrics`, text through `style`.
- **Agents can read and drive it** through the kit's socket, as any kit
  app: each icon is a button in its tree, with its name, whether it is
  running, unread and kept, and its key, and the icon's commands take
  that key (HACKING.md, "Shelf", Agents). `olo-screen tree` leaves layer
  surfaces out, Deskbar's too, so in an agent screen the Shelf shows only
  in pictures.
- **Survives in-place reloads.** The kept list is on disk, so a
  restarted Shelf comes back as it was.
- **Words** go through `tr!` into the catalogs in `data/words`, in every
  language.

## Where the code goes

- A crate `olo-shelf` in `apps/shelf/`, using `olo-kit`, `olo-protocol`,
  `olo-xdg` and `olo-files`. The workspace's `apps/*` glob picks it up,
  so `Cargo.toml` doesn't change.
- Outside `apps/shelf/`: the kit's `WindowCx::set_input_region`,
  `tip::hover_above`, `tip::hover_beside`, `olo_interface::moment_now`,
  `olo_kit::tracker::trash` and `empty_trash`, and
  `olo_kit::review::panel`; Deskbar's setting for its list of
  applications (`DeskbarSettings::list_apps`, with its check box in
  Preferences); `olo_xdg::apps::new_window_app`, shared with Deskbar;
  Preferences ▸ Shelf (`apps/preferences/src/shelf.rs`, its icon
  `data/icons/svg/shelf.svg`); Tracker's `--trash` and `--empty-trash`
  (with `FolderMsg::AskEmptyTrash`); app_server's moving of floating
  windows clear of any layer surface's new strip, and the Shelf among
  the launchers app_server gives a launch receipt (`ipc.rs`,
  `DesktopActivationToken`); and the word catalogs.

## Choices made

1. **Deskbar beside the Shelf.** Deskbar keeps its list of running apps
   unless "List running applications" is turned off (Preferences ▸
   Deskbar ▸ Applications), so nothing changes for anyone who doesn't
   turn the Shelf on.
2. **Clicking the app in front** does nothing, as on macOS.
3. **Workspaces.** The Shelf shows every running app, whatever workspace
   its windows are on. Clicking one whose windows are all on another
   workspace switches to that workspace.
4. **Magnification** is on by default.
5. **Look:** a floating panel in Deskbar's colours (above).
6. **Edges:** the bottom, the left or the right.
7. **The first start** keeps a starter set of apps (above).
8. **Hiding automatically**, with a choice of animation speed. The Shelf
   appears at once when the pointer reaches its edge and hides soon after
   it leaves.
9. **Displays:** one Shelf, on the display the pointer pushes against.
10. **Settings:** in Preferences ▸ Shelf, a panel of its own that edits
    `shelf.json`; the Shelf follows the file. Show the Shelf turns it on
    and off.
11. **Folders:** a click shows a menu of the folder's newest files, then
    Open in Tracker.
12. **Spacers:** among the kept apps, an icon's width or half of it, as
    macOS's spacer and small spacer, which macOS offers only through its
    `defaults` command. Added from an app's menu or the Shelf's, moved by
    dragging, taken out by dragging them off or by Remove Spacer.

## Known problems

- **A Chrome app window with no desktop entry is named badly.** A
  window Chrome opens for `--app=URL` with no entry for its app id is
  named from the app id's text after its last dot, as Deskbar names it
  too (`olo_xdg::apps::app_name`): `chrome-127.0.0.1__-Default` is
  "1__-Default". An installed web app has the entry Chrome writes, and
  Olo's own web apps are named by app_server, so only a page opened as
  an app by hand shows it.
