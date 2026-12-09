# Olo Agent Armada: machines for agents (not built)

**Not built.** Ben, 2026-12-08, on the lead's decisions pin:

- **S1:** "Remove it now; a real one (a container or machine per agent) later." The
  agents' sandbox went (ARMADA-HOST-15).
- **S2:** "Stop `oa machine` where it is; host setup sets up rootless containers; our
  VM tool stays for tests."

His model, in his words: "every agent just has access to all the same stuff that the
lead has, and runs in auto mode so the lead can approve anything it flags, and we just
instruct the subagents to do what we want and align them".

So what is built is stage 1 alone: `tools/dev/armada-vm`, a machine for the live tests
and for the release (its direct road: a QEMU on the computer and passt). An agent that
needs root, a service or another distribution runs a rootless container: Set Up's
"Let ACCOUNT run containers" step (ARMADA-HOST-9 R) gives the account what podman
needs. What follows is the design of `oa machine` (ARMADA-HOST-9 stages 2 and 3) as it
stood when it stopped, kept for the real sandbox S1 leaves for later. Where it leans on
the sandbox that went (bwrap, Landlock), it says so.

## What a real sandbox would want

From ARMADA-HOST-15's plan (what removing the sandbox does not take away):

1. One container (rootless podman) or one machine per agent, made by the daemon.
2. Its own home: the harness's sign-in copied in by the daemon, never the account's.
3. The project folder bound in read-write, and nothing else of the host's.
4. One socket in to the daemon, its own `d.sock`, which is still how it is known.
   `endpoints.rs` stays whole for that.
5. Its SSH through its `k.sock`, kept, so no key is ever inside.
6. Its screens through its supervisor channel, kept: the same protocol across a
   container's edge.
7. Its temp folder in the container; `~/tmp/olo-armada/ID` is a sound place to bind
   from.
8. A cgroup scope per agent for real CPU and memory limits (none exists today).
9. Network through the Token Pool's proxy alone, if wanted.
10. `access.rs`'s rules become walls again unchanged, because the people's socket is
    outside every container.

## Facts it was built on

- QEMU 10.2 (Fedora 44's) has KVM, `virtio-9p-pci`, `virtio-serial` with
  `virtserialport`, and `-sandbox on` (seccomp). It starts passt itself only since
  10.1, and Debian 13 has 10.0, so passt is started apart and joined by `-netdev
  stream` on a Unix socket, which both have.
- QEMU's own user network (slirp) always maps 10.0.2.2 to the host's loopback, where
  the Token Pool and every daemon's QUIC port listen; only `restrict=on` stops it, and
  that cuts the guest off from everything. passt with `--map-host-loopback none` maps
  none of it, with DNS through its own forward (`--dns-forward 169.254.0.53 --dns-host
  RESOLVER`). Debian 13, Ubuntu 24.04, Arch and openSUSE package passt.
- Debian's `genericcloud` kernel has no 9p; its `generic` image's kernel does.

## Stage 2: `oa machine`

### Who, and the commands

`oa machine` is an `oa` subcommand, so every harness has it with nothing per harness;
the skill's "Machines" section is all an agent reads to learn it. An agent uses its own
machines alone; a person may `list`, `ssh` and `down` any in their trees, as with jobs;
no agent reaches another's, its parent's included.

```
oa machine up NAME [--image fedora44|debian13] [--cpus N] [--memory MB] [--disk GB]
                   [--share PATH[:ro]]… [--forward tcp:P|udp:P]… [--packages a,b,…] [--no-wait]
oa machine ssh NAME [-- CMD…]
oa machine copy NAME FILE… DEST     (and NAME:FILE… DEST out)
oa machine list
oa machine down NAME
oa machine images [--rm IMAGE]
```

### What an agent names is data

| What | Allowed | Refused, said plainly |
|---|---|---|
| NAME | `[a-z][a-z0-9-]{0,31}` | anything else |
| `--packages` | each `[A-Za-z0-9][A-Za-z0-9.+_-]{0,63}`, at most 32 | a newline, a space, `:` or `[` |
| `--share` | an absolute path; `:ro` its only suffix; at most 4 | a comma (QEMU reads options from it), a NUL, a newline, `..` |
| `--forward` | `tcp:P` or `udp:P`, P from 1 to 65535; at most 8 | anything else |

The package list goes into the seed's user-data as a JSON array (YAML reads JSON, and
`serde_json` quotes it), so nothing named becomes YAML of its own; QEMU's and passt's
arguments are a `Vec` run with no shell. A share named `/x,readonly=off` or a package
named `a\n runcmd: [...]` is refused and nothing changes: no folder, no process, no
budget held.

### How a machine runs: three processes, each walled

1. **passt**, the guest's network, in an empty bwrap of its own (`/usr` read-only and
   the machine's socket folder), with `--map-host-loopback none`, its DNS forward, and
   one `-t 127.0.0.1/PORT:GUESTPORT` for SSH and for each forward.
2. **The machine's sandbox**, made as the agent's jobs' were, running `olo-armadad
   machine-init` (multicall). *Leaned on the agent's sandbox, which went: with none,
   this layer is the agent's own reach.*
3. **`machine-init`**: inside the agent's walls it opens with `O_PATH` the image, each
   share, the machine's folder, QEMU's files and `/dev/kvm`, so the kernel decides what
   a share may be and the daemon resolves no path an agent named; then a second
   Landlock layer from those descriptors alone (read: `/usr`, the image; read and
   write: the machine's folder, each read-write share, `/dev/kvm`; read: each `:ro`
   share; binding denied where the ABI has it), and `exec qemu-system-x86_64 -sandbox
   on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`. *The
   second layer stands without the first: it is still narrower than the agent.*

### Where it lives, and what removes it

- In the daemon's state, never where age cleans: `STATE/machines/AGENT-ID/NAME/`
  (0700) and `STATE/machine-images/`.
- Two levels: `NAME/` holds the daemon's record (the guest's host key, the client key's
  public half, the sizes; pids and start times in memory and in the handoff plan), and
  `NAME/run/`, the one folder the machine may write (the overlay disk, the seed, the
  passt, console and ready sockets, the console's last 1 MiB; QEMU's `TMPDIR`). What
  comes off its sockets is read as untrusted, bounded lines.
- Held by the daemon's table of running machines; an image by a count of the machines
  on it.
- Removed by the machine's end; by `oa prune` with the rest of what the host keeps of
  an agent; by the sweep at start, for any not handed over; an image by `oa machine
  images --rm` or the retention purge (by the last use the daemon recorded, never
  atime), never while a machine is on it.

### Disk, keys and seed

- A qcow2 overlay written natively over the read-only image, its virtual size `--disk
  GB`, so counting `--disk` bounds it.
- The guest's host key: an ed25519 pair made by the daemon, its private half in the
  seed and its public half in the record; `ssh` and `copy` (russh) take that key alone,
  and another key on the port is refused before anything is sent.
- The client key: the agent's own, made for the machine, in the agent's own folder.
- The seed: a small FAT image labelled `CIDATA` (the `fatfs` crate), attached
  read-only: the guest's user, sudo inside the guest, the keys, the packages, the
  shares' mounts, and a `runcmd` that writes one line to the ready channel.

### Ready, with nothing polled

A `virtserialport` named `olo.ready`, on a socket the daemon holds; the guest writes
`ready <cloud-init status>` once. `up` returns on that line, on QEMU's exit or on its
deadline (180 s, 300 s more with `--packages`), all in the daemon's event loop. Past
the deadline QEMU and passt are ended, the folder removed, the budget freed, and the
console's last 20 lines said with why. Nothing is left.

### Network

The guest reaches what its agent reaches outward, through passt, and nothing on the
host's loopback, IPv4 or IPv6. A service on all the host's addresses is reached through
the host's own address, as the agent reaches it. Forwards are passt's `-t`/`-u` on
`127.0.0.1` alone. Its live test listens on the host's `127.0.0.1:P` and `[::1]:P` and
tries `10.0.2.2:P`, the gateway and every address passt maps by default: neither is
ever reached, and the host's outward address is.

### Limits

| | Default | Ceiling (the host's setting) |
|---|---|---|
| processors | 2 | half the host's, at most 16 |
| memory | 2048 MB | the memory budget (half the host's memory) |
| disk | 20 GB | the disk budget (200 GB, or the state disk's free space less 20 GB) |
| machines per agent | | 2 |

Budgets read once at each `up`, never polled. Over one, `up` waits its turn and says
who holds it; `--no-wait` refuses. These counts were to move to ARMADA-HOST-8's
weighted slots.

### What ends a machine

`oa machine down`; its agent stopped by a person, pruned or its tree removed (a harness
that exits and is resumed doesn't); the guest powering off; a daemon restart; and,
after the lead's review, an agent not running for an hour (one timer armed at its end
and dropped at its start: nothing polls). Each end: SIGTERM, SIGKILL after 5 s, passt
after QEMU, the folder removed, the budget freed, one Activity line. QEMU and passt
held by pidfd.

### Across an update in place, and a restart

- Update in place: QEMU and passt stay children of the same process through the exec;
  the handoff plan gains `machines: [{agent, name, qemu, passt}]` (each a pid and start
  time); the new build takes each up by a pidfd checked against `/proc/PID/stat`, and
  reopens its sockets. A build inside it goes on.
- Restart (a stop, a crash, a reboot): what ran in a guest can't be resumed. The sweep
  at start ends every machine not handed over and tells its agent in one line.
- A downgrade: an older build ignores the plan's new field and leaves the machines
  running unwatched until its sweep: said in HACKING and the release's notes, with the
  one command that ends them.

### Images

Pinned in the tree (address, SHA-256, size limit): Fedora 44's Generic cloud image and
a dated Debian 13 `generic`. Fetched by the daemon direct, to `.part`, checked, then
renamed; a wrong digest is never run. `up` says how far the fetch is; Ctrl-C leaves no
`.part`, budget or process; two `up`s wanting the same image fetch it once; the request
names nothing of the host or account.

### Seen, and what a host can do

- Activity: "machine box up (fedora44, 2 CPUs, 2 GB, 20 GB disk)", "machine box down
  (why)". `oa machine list`: name, image, sizes, ports, up since, who holds the budget.
  The console in HOST-8 B's Jobs view, read-only.
- The daemon probes once, at its start: QEMU's version and devices, passt, `/dev/kvm`,
  the processor's flags. `DaemonStatus.machines` (`serde(default)`) says ready, or why
  not with its remedy (QEMU or passt not installed: Set Up Again; QEMU with no 9p or
  serial; too old, below 8.2; `/dev/kvm` not the account's: Set Up Again adds it to
  `kvm`; no virtualisation: the firmware, or nested; aarch64: not yet).
- Set Up: "Let agents start virtual machines (installs QEMU and passt)", ticked by
  default; `oa setup-host --no-machines` leaves it out. Fedora `qemu-system-x86-core
  passt`; Debian and Ubuntu `--no-install-recommends qemu-system-x86 passt`; Arch
  `qemu-base passt`; openSUSE `qemu-x86 passt`. The probe gains `QEMU=`, `QEMU_9P=`,
  `PASST=`, `KVM_OK=` and `VIRT=`.

### An older daemon or app

A new `oa` against an older daemon: "this host's Armada daemon is older than machines:
update it", exit 2. A new daemon and an older app: the status field ignored by
`serde(default)`, the new events (`MachineUp`, `MachineDown`) kept from older apps by
their Hello's protocol version, which goes up by one.

## Stage 3: sudo

Designed as "Allow Host Sudo taken away" from agents' sandboxes. Done otherwise:
ARMADA-HOST-15 took `NO_NEW_PRIVS` out of every run, and ARMADA-HOST-9 R takes Set Up's
passwordless sudo option away (Ben's E5), says where an earlier Set Up left it that
every agent on that host can be root, and offers Take Back….

## Risks it named

- passt runs outside the agent's walls; it sees no file and its network is the host's
  to every agent anyway.
- 9p in Debian 13's `generic` kernel, checked first; without it Debian refuses
  `--share`.
- The handover's new field in a format an older build reads (above, a downgrade).
