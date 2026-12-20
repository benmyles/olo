# Remote windows: a program there, its windows here

A prototype, of two parts. Olo's own apps come first below, then every other
program ("Programs that aren't Olo's"). An Olo app runs on another computer and its windows show among
the person's own, drawn by their own computer. Agent Screens sends pixels
(HACKING, "A screen's pane"). This sends what the app drew.

## Where it splits

A BeOS app sent drawing commands to `app_server`. An Olo window has the same
seam inside the program: its looper makes a `Commit` (`crates/interface`,
`stage.rs`), and the display thread's `Stage` draws it. A commit holds each
view's drawing, where each goes and what scrolls. A drawing never changes
once made. The stage scrolls a kit scroller without asking the looper.

So the looper stays on the host and the stage moves to the person's computer:

| Crosses | From | Carries |
|---|---|---|
| `Commit` | host | new drawings, new glyphs and pictures, places, scrollers |
| `WindowEvent` | person | input, size and scale, scroll positions |

## What is there

- `apps/remote` (`olo-remote HOST PROGRAM`) runs the app over the system's
  `ssh` and opens a window here for each of its own.
- `crates/interface/src/remote.rs` is both ends of the connection. An app
  started with `OLO_REMOTE=session` listens on the socket that
  `olo-outside` gives it as its standard input.
  Both ends use the host's window numbers, so a menu finds its parent.
- `crates/interface/src/scene/wire.rs` writes a commit as bytes and reads it
  back. `OLO_REMOTE_TAP=FILE` checks that inside any Olo app: every commit is
  written, read back and compared, with a line of JSON for each.
- `apps/remote/pack.sh` packs apps for a host with no Olo on it.

What changes by itself makes a commit every 16 ms, timed by the program's
end. (Timed by the viewer's frames, each waited a trip there and back: 4 a
second with 230 ms between the two, 60 now.) Lists are drawn 2,048 points
past what shows, each way, so a quick scroll doesn't outrun the server.

The viewer does these before the program answers:

- It shows letters typed in Terminal. The program sends where its caret is,
  the text before it and a sheet of drawn letters, and the viewer puts each
  letter at the caret until the program's own drawing has it
  (`crates/interface/src/typing.rs`). At a shell's own command line the
  first letter shows at once, whatever the prompt says. The shell must be in
  the foreground and editing its line, with a prompt that has a mark (`$`,
  `❯`). For another program, such as ssh or tmux, none shows on a new line
  until the program has drawn a typed letter as itself. After that, a prompt
  of that program's with the same mark shows the first letter at once. A
  prompt that ends in `:` or `?` gets no such trust, letters typed ahead of a
  prompt don't count for it, and the program sends no caret while a password
  is read with echo off.
- It shows letters typed in the kit's text editor and text fields too, from
  the first one: they hide nothing, and a password field never says where its
  caret is. Each letter has its own width, and the viewer moves the rest of
  the line along by drawing it again from the program's drawing. A letter
  typed over a field's selection takes its place. It stops where the line
  would wrap or run out of its field. It waits for the program on centred,
  right-aligned and justified text, before a tab, in a table, on an empty
  Markdown line, and in a field with a limit on its length.
- It shows buttons, check boxes and toolbar buttons pointed at, pressed and
  let go of. The program sends each control's drawing in four states
  (`stage::Looks`); `ControlState::clicked` draws one as a click will leave
  it, which only a check box uses so far.
- It shades a row or menu item that is pressed, until the host answers. The
  shade's look is a stand-in for a designer's.
- It moves a scroll bar's knob with what it scrolls, and drags it. The
  program hears where the scroller got to, as it does for the wheel.
- It scrolls what draws only its own visible part: Terminal's scrollback and
  the kit's text editor. Each says so as it paints
  (`Painter::scrolls_itself`) and draws 2,048 points past its view
  (`drawn_past`). Both ends may move it at once, as when output comes in
  while the person scrolls. So the viewer sends how far it has scrolled in
  all, and each drawing says how much of that it takes in. The viewer puts
  the drawing where the program has it, then adds the scrolling the program
  hasn't heard of. Scrolling to an end means the end as the program has it.
  A program in Terminal that takes the wheel itself still gets it. An editor
  in page view, or with lines not wrapped, waits for the host.
- It picks the pointer's shape. Each region of a commit says the shape over
  it.

A window has at most sixteen commits on the way. Past that its newest waits
and stands for those before it, so a slow link shows the latest.

Tried on 2026-12-20 with Tracker, Terminal, StyledEdit and Preferences:
typing, menus, an alert, a change of scale, and Tracker and Terminal in a
Debian 12 container with no fonts and no session. A relay added 40 ms each
way for Tracker, Terminal and Preferences. With the host's Tracker stopped
(`SIGSTOP`), its list still scrolled here. It then ran on a
real server, 230 ms there and back: it worked, and lagged.

Measured on 2026-12-20, dev build, 1×, software drawing, bytes after zstd:

| | Commits | Bytes | Largest commit |
|---|---|---|---|
| StyledEdit opens on 1,500 lines | 34 | 24,241 | 9,405 |
| A click in its text | 4 | 419 | 339 |
| 35 characters typed | 39 | 4,814 | 243 |
| 20 scroll steps of 40 points in its text | 44 | 32,968 | 1,762 |
| Preferences opens | 19 | 39,847 | 11,058 |
| Its Keyboard panel opens | 5 | 14,490 | 13,759 |

Every commit of these read back the same.

## What is shown early, and what waits

The viewer shows early only what is all but certain: letters typed, a control
pressed, a check box ticked, scrolling, the pointer's shape. Everything else
waits for the host, one trip there and back, and is not guessed at.

- The host answers every input, with a commit or with `ToViewer::Answered`
  when nothing came of it. What is shown early stays until that answer.
  (Timers did this before. A tick went away and came back when the pointer
  left the box before the answer.)
- A window whose host has not answered for 700 ms says "(Waiting…)" in its
  title until it does.
- Nothing may cost a second trip. A new window is drawn at once, at the size
  asked for and the last window's scale. (A menu took two trips: the host
  waited to hear its window's size.)
- A drawing made again goes as what differs from the one it replaces: glyphs
  that moved are named, not sent (`wire::put_glyphs`). Five notches of the
  wheel in StyledEdit took 94 KB or more, and 8 KB now. Size is delay too: a
  connection that was idle sends about 14 KB before it waits for a reply.

To find faults, film the windows at the link's real delay, with the pointer
moving on after each click. Pictures of a stopped host missed the check box.

## Programs that aren't Olo's

Firefox, GTK, Qt and Electron programs draw their own pixels, so there is no
drawing to send. `olo-remote HOST firefox` runs the program under
`olo-outside` there. That is a Wayland compositor with no screen and no GPU
(`apps/remote/src/bin/olo-outside`, on our Smithay). Each window, menu and
dialog of the program becomes a window of the person's desktop
(`apps/remote/src/show.rs`), so they mix with local ones. It doesn't use
app_server, which needs a GPU and draws a whole desktop.

- **One trip for a menu.** The program asks its screen for sizes, places and
  a turn to draw, several times for each window. `olo-outside` answers these
  itself and tells the viewer. The desktop here then says the real size or
  place, and the program hears of it only if it differs.
- **Only what changed is sent** (`pixels.rs`). A window is cut into cells of
  32 by 16 pixels, and the ones that differ go. A part that scrolled goes as
  how far it moved. Everything goes through one zstd stream, so what was sent
  before is short the next time. Pixels go as planes (green, then red and blue
  less green), which halves a page of text: 98 KB for 1,564 by 1,580 pixels.
- **A change is one message, and shows at once, whole.** Text is always
  exact. From 48 cells on, photographs go as JPEG, and from 600 at half their
  size, so that a large page is there as soon as a small one. Once they have
  stood still for 150 ms they go again at a quality that looks the same, and
  after 1 s exactly. That takes half of what the line holds, in pieces, so a
  click's answer doesn't wait behind it. The viewer shows none of the pieces
  till the last has come. A cell that changes more than 8 times a second is
  taken for part of a video and stays JPEG until it stops.
  Changes went in small pieces for a day, what was round the pointer first,
  each shown as it came. A page then put itself together out of order, and it
  felt slow and broken.
- **A new size shows once the program has drawn for it.** Firefox takes a size
  in steps, its frame first and then what is in it. A window is sent at its
  new size once it has drawn nothing for 50 ms, or after 200 ms.
- **What the person does goes ahead of a video.** For 0.7 s after a movement,
  a press or a key, in a window with something in it that moves by itself, a
  small change that is no part of that (a button lit, a letter) is sent by
  itself before the next picture of the video. The program may draw then even
  while the line is full, and the next picture waits up to 60 ms for it. A
  video's pictures are made on a thread, and never more of them are sent than
  arrive on time, for what is on its way can't be overtaken. One change is
  never split: a new page is still one picture. Scrolling isn't taken for a
  video.
- **A slow link drops pictures, not input.** At most 12 pictures of a window
  are on their way, in twice as many bytes as the line holds. That is the
  fastest rate of the last eight full round trips, times the quickest trip.
  How late a piece is says little: TCP starts slowly after a pause, and taking
  that for a slow line left the line idle. The program gets its next turn to
  draw when there is room.
- **A program starts once the viewer's screen is known**, for it picks its
  first size by that. A window is told it is on the screen only once it has a
  picture. Firefox, told sooner, opened at its least size, 500 by 200.
- **The connection is the best of five** (`race.rs`). Far networks spread
  connections over parallel lines, and one of the lines may be bad. To a host
  220 ms away, 18 of 40 ssh connections carried 0.1 to 0.6 Mbit/s and most of
  the others 10 to 22, each for as long as it was watched; 8 MB took 2.9 s by
  one and 406 s by the next. A ping lost nothing. So five connections start
  at once, each carries 256 KB here and 32 KB there, the first to finish is
  kept and the others are closed. Olo's own apps are connected so too. Where
  ssh must ask for something, one ordinary connection is made.
- **A connection that goes bad is replaced.** When an input has had no answer
  for a second, and every 7 s, the viewer asks `olo-outside` itself, not the
  program, for an answer. If none comes in 2.5 s, it races five more and goes
  on with the same session by the winner, at most every 20 s. In a trial this
  took 5 s from the click that got no answer.
- **TCP's slow start is most of what a new page takes.** After a pause of
  about a round trip, Linux sends 15 KB in the first trip and twice as much in
  each one after. With a 214 ms trip, 450 KB take 1.18 s then, and 0.18 s on a
  connection that was not idle. `net.ipv4.tcp_slow_start_after_idle=0` on the
  host keeps the speed. It needs root there and holds for all its connections,
  so `olo-remote` does not set it.
- **Letters on their way show in a box at the caret.** The program draws a
  letter about one trip after it is typed. Until then the letter is in a slate
  box over the caret, and it leaves the box with the picture that has it. The
  program says where its caret is, and the text round it, for input methods
  (`text-input-v3`). Firefox gives the place from before its last letter, so
  the box is moved past that letter. Password fields, terminals and programs
  that don't say where the caret is get no box.
- **The program outlives the connection.** It runs in a session of its own on
  the host. When the connection is lost the windows stay, say
  "Reconnecting…", and go on where they were. Stop `olo-remote`, and the
  list of what is running (below) brings the same windows back, at another
  scale too. Sessions and their logs are in `~/.cache/olo-outside`, which only the person
  can open. What is typed while it reconnects is dropped.
- A window is moved and takes its new size here at once, with its old picture
  till the new one comes. Where the program draws its own shadow, that goes
  round the new size. What was in the window stays where it was, and past it
  is one colour. That is drawn within 5 ms on a 2,880 by 1,800 screen at 2×,
  so it keeps up with 120 Hz. The drag itself begins when the program asks for it, a trip
  after the press: only the program knows what a press on its frame is for.
- A window whose program draws its own title bar says "Waiting…" or
  "Reconnecting…" in a slate label at its top. The label and the box are
  stand-ins for a designer's.

Tried on 2026-12-20 on one computer, with a relay adding 115 ms each way, at
1×, 1.5× and 2×: Mousepad, Text Editor and Calculator (GTK 3 and 4), Kate,
Alacritty, Firefox and VS Code. Their frames, menus and look were as they are
when run here. Bytes after zstd, 1×:

| | Bytes |
|---|---|
| Mousepad opens on 300 lines | 9,448 |
| Its File menu opens | 12,658 |
| Five notches of the wheel (22 lines) | 4,268 |
| Firefox: 18 characters typed in a page | 5,903 |
| Firefox: five notches of the wheel | 7,814 |
| Firefox: a 640 by 360 picture that changes all the time, each second | 241,000 |

Firefox at 2×, on a 2,880 by 1,800 screen, on that host, with
`tcp_slow_start_after_idle=0` there (three runs): the window is there 5.3 s
after the command, 3.8 s of it logging in and the race. A page of photographs
shows 0.4 s after the click (0.4 to 0.8 s in the run with the worst line), a
window maximized for the first time after 0.75 s. A video 1,280 device pixels
wide plays at 23 pictures a second, and one of 2,560 at 7.

On the same host a button beside a video 1,920 pixels wide was lit 0.52 s after
the pointer came to it before that, and 0.28 s with it. On a still page
it is lit after 0.23 s, of which 0.22 s is the distance.

`apps/remote/tests/outside.rs` runs a real Wayland program through it, loses
the connection and goes back.

What it can't do: programs that only speak X11, sound, files copied or dragged
between the two computers, pasting a selection with the middle button, input methods, touch, and tablets. Video
and games show a few pictures a second at best. A program that insists on a
GPU draws in software there. Whether a host's login manager ends the session
at logout is untested (systemd's `KillUserProcesses=yes` would).

## An Olo app outlives the connection

`olo-outside` starts an Olo app too, in a session with a socket in
`~/.cache/olo-outside`. `ssh` runs a relay to that socket, so a lost
connection ends the relay and not the app.

- **A lost connection resumes** (`remote/resume.rs`). Each end counts the
  messages it gets and keeps those it sent until the other has them. A new
  connection starts with both counts, and each end sends what the other lacks.
  What was typed as the line went is not lost and comes once.
- **A silent connection is replaced** (`remote/link.rs`). While something it
  said may not have come, the viewer asks after 1 s how much has. If 4 s pass
  without an answer, it connects again beside the old connection. With nothing
  said, nothing is asked and neither end wakes.
- **While it's lost**, the windows stay and their titles say "Reconnecting…".
  Keys and presses then go nowhere and show nothing, so none acts later on
  something the person can't see now. Releases are kept and sent.
- **A window is its program's** to the desktop here, not `olo-remote`'s: it
  has the program's app id. So a StyledEdit there is grouped with the
  StyledEdits here, and has its name and icon in Deskbar. Its title says
  which computer it's on.
- **A new viewer starts afresh** (`remote/session.rs`): the session
  reopened, after the first viewer was stopped or its computer restarted. The app tells
  it of each window and draws them all again. An open menu closes.
- A viewer whose app was taken up by another is told so and ends.

The test `a_program_goes_on_by_another_connection_and_for_another_viewer` in
`remote/tests.rs` runs an app through all of these but the silent connection.

## Starting another, and going back

`olo-remote HOST PROGRAM` starts a new one each time. The viewer makes up a
token that names the session, so a connection lost before the viewer hears of
its session goes to the same one and not to a second. If others were left
running that nobody shows, the command prints their titles.

`olo-remote HOST` opens a window that lists what is running there
(`running.rs`), over one connection kept while it's open
(`olo-outside --sessions`, `sessions.rs`). It asks again when the window gets
the keyboard and after something is done in it, and otherwise not at all.
`--list`, `--again SESSION` and `--close SESSION` do the same from a shell or
for an agent.

- **Reopen** starts another `olo-remote`, so the windows stay when the list is
  closed.
- **Close Program** asks each main window to close, as its close box does. A
  program with unsaved work stays, with its question. After 4 s the list says
  so, and the question is there when it's reopened.
- A session answers two questions from anyone on its socket, beside showing
  itself: how it stands (`Standing`: titles, whether it's shown, how long it
  hasn't been) and to close.
- The socket of a session that ended is removed when the list is next read.
  What its program said is kept for a week.

## Copy and paste

`crates/remote-clip` is both ends of it, for Olo's apps and other programs.

- A copy sends only the types it can be pasted as. The contents go over when
  something pastes them, as the one type it asks for. Text takes one trip.
- They go in pieces of 64 KB, eight on their way at most, so that typing and
  pictures get through beside a large one.
- The viewer guards the person's clipboard. A host may read it, or put
  something on it, within ten seconds of a key or a button pressed in one of
  its windows, and otherwise gets nothing. A host that means harm can still
  read the clipboard in those ten seconds. It hears the types of what was
  copied here only while one of its windows has the keyboard.
- The viewer sets the clipboard by `ext_data_control_v1`, which needs no
  keyboard focus: a copy arrives a trip after the key, when the person may be
  in another window already. The viewer's own copies carry a type of its own,
  so that it doesn't tell the host of them as news.
- Types that name files (`text/uri-list` and file managers' own) stay where
  they are, as their paths mean nothing on the other computer.
- Programs wait only so long for a paste. Firefox gave up on a 2.7 MB picture
  over a line of 25 Mbit/s. The picture is taken to its end all the same and
  kept (64 MB at most) until something else is copied, so a second paste has it.

## Not there yet

- The words of the list of programs aren't in the catalogs yet.
- A program left running that hangs can't be ended from the list: closing asks
  it, as its window's close box does.
- A window closed while the connection is lost closes once it's back.
- The connection should be Olo's own SSH, in process, as Rex's is.
- A jump of more than 2,048 points (a scroll bar dragged far) shows blank
  until the host answers.
- Opening a file from Tracker starts another app on the host, which has no
  viewer. The app's one connection should carry those windows too.
- Videos and GPU pictures (`PaintSurface`), other programs' pictures inside a
  window (`externals`), sight watches, files dragged in or out, and the text
  round the caret for input methods.
- Panels that set up the desktop wait for an `app_server` the host lacks.
- A video codec, for large videos. QUIC was considered and isn't needed: a
  good connection brings 400 KB in one trip.
- Five connections ask five times where a key wants a touch or a yes each
  time it is used. There should be a way to ask for one.
- Both ends must be one build's (`remote::VERSION`).
- Old glyphs and pictures are never dropped at either end.
- An Olo app's tests cover typing and scrolling, not the connection or the
  controls' looks, and no designer has looked at how a far
  window is marked (its title ends "on HOST" for now).
