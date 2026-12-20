//! The program's end of the connection: a session that goes on whether or
//! not anyone shows it. `olo-outside` starts the program with the session's
//! socket as its standard input, and is what connects there.

use std::{
    io::{BufReader, Read as _, Write as _},
    net::Shutdown,
    os::{
        fd::{AsRawFd as _, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
};

use super::*;

/// What a connection may say first instead of that it shows the program, and
/// what it's told if it does (`olo-outside`).
const STANDING: u8 = b'i';
const CLOSE: u8 = b'x';
const YES: u8 = b'y';

/// How long the first viewer may take to come; another to say hello; and
/// one that should still be there to say so, when another asks.
const FIRST: Duration = Duration::from_secs(60);
const HELLO_IN: Duration = Duration::from_secs(10);
const STILL_THERE: Duration = Duration::from_secs(3);

/// Who shows the program, by which connection.
#[derive(Default)]
pub(super) struct Shown {
    viewer: u64,
    stream: Option<UnixStream>,
    /// Since when nobody has, once someone did.
    left: Option<Instant>,
    /// Told once all that was said by it has gone.
    written: Option<mpsc::Receiver<()>>,
}

/// What came, and by which connection it still may.
#[derive(Default)]
pub(super) struct Receiving {
    line: u64,
    got: u64,
    /// When something last came.
    heard: Option<Instant>,
}

/// Standard input, if it's the socket of a session: whatever the program
/// runs itself has nothing there. The program reads nothing from then on.
pub(super) fn listener() -> anyhow::Result<UnixListener> {
    let (mut listens, mut size) = (0 as libc::c_int, size_of::<libc::c_int>() as libc::socklen_t);
    // SAFETY: plain calls on descriptor 0; the copy of it is owned once, by
    // what is returned.
    unsafe {
        if libc::getsockopt(0, libc::SOL_SOCKET, libc::SO_ACCEPTCONN, (&raw mut listens).cast(), &mut size) < 0 || listens == 0 {
            bail!("it wasn't started by olo-outside");
        }
        let socket = libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3);
        if socket < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let socket = OwnedFd::from_raw_fd(socket);
        let nothing = std::fs::File::open("/dev/null")?;
        if libc::dup2(nothing.as_raw_fd(), 0) < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(UnixListener::from(socket))
    }
}

impl Host {
    /// Waits for the first viewer, and goes on taking others after.
    pub(super) fn serve(&'static self, listener: UnixListener) -> anyhow::Result<()> {
        let (met, first) = mpsc::channel();
        std::thread::Builder::new().name("remote-listen".into()).spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let met = met.clone();
                // (Each by itself: one that says nothing holds up no other.)
                let _ = std::thread::Builder::new().name("remote-read".into()).spawn(move || {
                    if let Err(e) = self.greet(stream, &met) {
                        eprintln!("a viewer came and went: {e:#}");
                    }
                });
            }
        })?;
        first.recv_timeout(FIRST).context("none came")
    }

    fn receiving(&self) -> std::sync::MutexGuard<'_, Receiving> {
        self.receiving.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether someone is at the other end now: asked, not supposed, for a
    /// line can be gone for long before anything here hears of it.
    fn is_shown(&self) -> bool {
        let (tell, there) = mpsc::channel();
        *self.asks.lock().unwrap_or_else(PoisonError::into_inner) = Some(tell);
        let sending = self.sending();
        if !sending.has_line() {
            return false;
        }
        sending.aside(&Arc::new(message(PING, &[])));
        drop(sending);
        there.recv_timeout(STILL_THERE).is_ok()
    }

    fn standing(&self) -> Standing {
        let shown = self.is_shown();
        let left = self.shown.lock().unwrap_or_else(PoisonError::into_inner).left.or(self.receiving().heard);
        let titles = self.windows().values().filter(|w| !w.1).map(|w| w.0.clone()).collect();
        Standing { titles, shown, left: if shown { 0 } else { left.map_or(0, |at| at.elapsed().as_secs()) } }
    }

    fn greet(&'static self, mut stream: UnixStream, met: &mpsc::Sender<()>) -> anyhow::Result<()> {
        stream.set_read_timeout(Some(HELLO_IN))?;
        let mut how = [0];
        // (Only to see whether a session is here: it says nothing.)
        if stream.read(&mut how)? == 0 {
            return Ok(());
        }
        match how[0] {
            STANDING => {
                stream.write_all(&serde_json::to_vec(&self.standing())?)?;
                return Ok(());
            }
            CLOSE => {
                // (As the person would: it may ask something first.)
                let its: Vec<u64> = self.windows().iter().filter(|(_, w)| !w.1).map(|(id, _)| *id).collect();
                its.into_iter().for_each(|id| heard(ToHost::Event(id, Event::CloseRequested)));
                stream.write_all(&[YES])?;
                return Ok(());
            }
            _ => {}
        }
        stream.write_all(&[YES])?;
        let mut from = BufReader::new(stream.try_clone()?);
        // (One that only asked has gone again.)
        let Some((kind, hello)) = next_message(&mut from)? else { return Ok(()) };
        if kind != HELLO {
            bail!("it didn't say hello");
        }
        let hello: Hello = serde_json::from_slice(&hello).context("it spoke first of something else")?;
        stream.set_read_timeout(None)?;

        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let again = hello.got.filter(|_| shown.viewer == hello.viewer);
        let refused = if hello.version != VERSION {
            Some(format!("olo-remote speaks version {}, and the program there {VERSION}: give both computers the same build", hello.version))
        } else if hello.got.is_some() && again.is_none() {
            Some("the program is shown somewhere else now".to_owned())
        } else {
            None
        };
        if refused.is_some() {
            let answer = Welcome { session: self.session.clone(), got: 0, refused };
            stream.write_all(&message(HELLO, &serde_json::to_vec(&answer)?))?;
            return Ok(());
        }
        // (The connection before this one: nothing more is taken by it.)
        let line = {
            let mut receiving = self.receiving();
            receiving.line += 1;
            receiving.line
        };
        if let Some(before) = shown.stream.take() {
            let _ = before.shutdown(Shutdown::Both);
        }
        let (to, messages) = mpsc::channel::<Message>();
        let (done, written) = mpsc::channel();
        let mut writes = stream.try_clone()?;
        std::thread::Builder::new().name("remote-write".into()).spawn(move || {
            while let Ok(m) = messages.recv() {
                if writes.write_all(&m).is_err() {
                    break;
                }
            }
            let _ = writes.shutdown(Shutdown::Write);
            let _ = done.send(());
        })?;
        *shown = Shown { viewer: hello.viewer, stream: Some(stream), left: None, written: Some(written) };
        drop(shown);

        let welcome = move |got| {
            let answer = Welcome { session: self.session.clone(), got, refused: None };
            let _ = to.send(Arc::new(message(HELLO, &serde_json::to_vec(&answer).expect("a message is plain data"))));
            to
        };
        match again {
            Some(has) => {
                let to = welcome(self.receiving().got);
                if !self.sending().resume(has, to) {
                    bail!("it has what was never said");
                }
            }
            None => {
                self.receiving().got = 0;
                let start = move || {
                    *self.sending() = Sending::default();
                    self.sending().resume(0, welcome(0));
                };
                if self.displays.set(hello.displays).is_ok() {
                    start();
                    let _ = met.send(());
                } else {
                    // (Between what the windows say, none of which is half
                    // for this viewer and half for the one before.)
                    self.passing().clear();
                    let (done, ready) = mpsc::channel();
                    display().post(move |on| {
                        start();
                        let mut stages: Vec<_> = on.stages.values().cloned().collect();
                        stages.sort_by_key(|s| s.id());
                        stages.iter().for_each(|s| s.shown_afresh());
                        crate::app::all_windows(|cx| cx.refresh());
                        let _ = done.send(());
                    });
                    ready.recv().context("the program is ending")?;
                }
            }
        }
        let ended = self.read(&mut from, line);
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let receiving = self.receiving();
        if receiving.line == line {
            self.sending().cut();
            shown.left = Some(Instant::now());
        }
        ended
    }

    /// Takes what comes by a connection, until it ends or another is made.
    fn read(&self, from: &mut impl Read, line: u64) -> anyhow::Result<()> {
        while let Some((kind, bytes)) = next_message(from)? {
            let mut receiving = self.receiving();
            if receiving.line != line {
                break;
            }
            receiving.heard = Some(Instant::now());
            match kind {
                PING => self.say_got(receiving.got),
                GOT => {
                    self.sending().has(count(&bytes)?);
                    if let Some(asks) = self.asks.lock().unwrap_or_else(PoisonError::into_inner).take() {
                        let _ = asks.send(());
                    }
                }
                _ => {
                    receiving.got += 1;
                    if receiving.got.is_multiple_of(resume::EVERY) {
                        self.say_got(receiving.got);
                    }
                    match (kind, clip_said(&bytes)) {
                        (CLIP, Some((clip, piece))) => self.clip(clip, piece),
                        (JSON, _) => match serde_json::from_slice(&bytes) {
                            Ok(said) => heard(said),
                            Err(e) => eprintln!("the viewer said something not understood: {e}"),
                        },
                        _ => eprintln!("the viewer said something not understood"),
                    }
                }
            }
        }
        Ok(())
    }

    fn say_got(&self, got: u64) {
        self.sending().aside(&Arc::new(message(GOT, &got.to_le_bytes())));
    }

    /// The program has ended: the viewer hears so, after all else.
    pub(super) fn finish(&self) {
        let mut sending = self.sending();
        sending.aside(&Arc::new(message(BYE, &[])));
        sending.cut();
        drop(sending);
        let written = self.shown.lock().unwrap_or_else(PoisonError::into_inner).written.take();
        if let Some(written) = written {
            let _ = written.recv_timeout(Duration::from_secs(2));
        }
    }
}
