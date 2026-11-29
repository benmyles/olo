# Mail: a study of the mail programs people love, and Olo Mail

Ben, 2026-11-17: "study up the most loved email apps by people in 2026
and use their approaches and features as inspiration". What each of the
programs people choose (and keep paying for) does best, what BeOS's own
mail did, and what Olo Mail takes from each: the reasons behind the
choices in `apps/mail` and `crates/mail` (HACKING.md, "Mail").

## What people love, program by program

**Superhuman: speed, and the keyboard.** What its people praise first
is that nothing waits: every key acts at once, and the network catches
up behind (an archive is gone from the list before the server hears of
it, and Undo is a key away). Triage is the keyboard's: `j` and `k`
step, `e` archives, `h` snoozes ("remind me"), `r` replies, `c` writes,
`/` searches, a command palette for the rest. Inbox Zero is the goal it
designs for: a message is dealt with once and goes. Split inboxes
(important, news, the rest) and the read status of what was sent are
its paid extras; the speed is what's kept.

**Mimestream: native, and Gmail as Gmail is.** A Mac program written
for Gmail alone: labels are labels (a message in two of them is one
message, not two copies), its categories and filters are Gmail's own,
and it opens instantly because it is the platform's own controls and
not a web page. People love that it feels like the system's Mail with
Gmail's model underneath, that several accounts sit together without
being mixed, and that it signs in with Google's own sign-in, never an
app password.

**Fastmail: one search, snooze, and clarity.** Its search is one field
with words that narrow it (`from:`, `has:attachment`, `is:unread`,
`in:`), the same everywhere, and fast. Snooze is the server's (a
message comes back to the inbox, at the top, at its time). Masked
addresses (one address a site, each to turn off) and plain settings
pages make people trust it: what a thing does is said where it is.

**Apple Mail: reading.** Three panes, mailboxes down the left with
their unread counts, the list in the middle (sender bold, subject,
two lines of the message, the time at the right, a blue dot for what's
unread), and the conversation at the right, the newest message open and
the rest folded to a line each. Unified mailboxes (All Inboxes, Flagged,
VIP) sit over each account's own. Its reading pane is what people point
to: the message's own typography, quiet chrome, nothing in the way.

**BeOS's BeMail and Tracker: light, native craft.** A message was a
file with attributes (from, subject, when, status), so Tracker itself
was the mailbox: a query for unread mail was a window, sorted by any
column, and a message opened in a small window of its own with a field
for each header. Nothing was a web view; everything was the system's
own controls, bevelled, quick, and the same as every other app's.
BeMail's composer had the From, To, Subject, Cc and Bcc fields over
the text and an attachments well under it.

## What Olo Mail takes

* **Every account in one place, each still itself** (Apple Mail's
  unified mailboxes, Mimestream's accounts side by side): All Inboxes,
  Unread, Starred, Snoozed, Sent, Drafts, Archive and Trash over every
  account, and under them each account's own mailboxes and labels with
  their counts. Gmail's labels are its folders over IMAP, and one
  message in INBOX and All Mail is one message (its Message-ID), as
  Mimestream has it. Google accounts sign in with Google's own sign-in
  (XOAUTH2, `olo_google`), app passwords only where that isn't there.
* **Nothing waits** (Superhuman): every change shows at once and is
  sent to the server on a worker after; Edit ▸ Undo takes it back
  (archive, move, read, star, trash, snooze). The list and the reading
  pane come from the local store, so the window opens on the mail it
  had, and a sync only adds what changed (UIDVALIDITY and UIDs).
* **The keyboard's triage** (Superhuman, Gmail's own keys): `j`/`k`,
  Return, `e`, `s`, `h`, `r`, `a`, `f`, `c`, `/`, ⌘[ and ⌘]; the menus
  say each key, and the command palette has every command.
* **One search field with words** (Fastmail): `from:`, `to:`,
  `subject:`, `has:attachment`, `is:unread`, `is:starred`, `in:`, found
  in the local store as it's typed, and on the servers for what isn't
  kept.
* **Snooze that comes back** (Fastmail, Superhuman): a conversation
  snoozed leaves the inbox until its time, then comes back at the top,
  unread, with a notification.
* **Reading as Apple Mail reads** (and BeOS: no web view): the
  conversation's messages down the pane, the newest open, the others a
  line each; a message's HTML made safe and readable blocks (paragraphs,
  headings, quotes, lists, links) drawn with Olo's text, never a
  browser's; pictures from the web are never fetched (no tracking);
  attachments as a row of buttons under the message (Save, Quick Look
  in the Viewer).
* **BeOS's craft**: Olo's own controls, bevelled buttons, sunken wells,
  square lines between the panes, no rounded web cards; the composer a
  window of its own with BeMail's fields over the text and the
  attachments under it.
* **Three panes that give way** (Olo's tiling rule): beside each other
  where there's room, the mailboxes behind a toggle where there isn't,
  and in a third of a screen the list alone, the conversation in front
  of it once one is opened with a way back.
* **An assistant that asks first** (Weather's and Calendar's, Ben,
  2026-11-17): it answers from the mail that's kept, takes the person
  to a conversation, holds a conversation of several turns, and may
  propose a reply, an archive, a move, a snooze: each shown as a card
  with what it would do and Approve and Cancel. Nothing is changed or
  sent until the person approves that card.
* **The rest of Olo**: notifications for new mail (a click opens it),
  Deskbar's Unread Mail widget, agents' commands (list, select, search,
  archive, compose, ask), and the window as it was after an upgrade in
  place.

## What it leaves for later

Gmail's categories (Primary, Promotions) and split inboxes, read
receipts, send later, masked addresses (Fastmail's API, not IMAP), a
contacts book (addresses are completed from mail that's kept), and the
server's own snooze (Fastmail's is JMAP's; over IMAP snooze is kept on
this computer). Each is in docs/TODO.md.
