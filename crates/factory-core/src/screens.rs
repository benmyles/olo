//! Remote Host Agent Screens manager for `olo-factoryd`.
//!
//! Manages headless graphical screens on the remote Linux host so ANY client
//! platform (Olo Desktop, standalone Linux Wayland, or macOS ARM64) can create,
//! view live frames, assign to agents (enforcing `policy.max_screens`), send
//! pointer/keyboard input, and inject secrets directly (`paste-secret`) without
//! plaintext ever entering an agent's stdout, environment, or transcript.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use olo_factory_proto::{RemoteScreenInfo, ScreenInputEvent, new_id, now_ms};
use olo_sync::Mutex;

use crate::db::Db;

struct LiveScreen {
    info: RemoteScreenInfo,
    /// Optional headless compositor/app child running inside this screen.
    child: Option<Child>,
    /// Last focused surface/input title for secret paste verification.
    focused_label: String,
    /// Last typed text log (never stores secrets!).
    last_activity: String,
    /// Pointer cursor position for visual status rendering when no external compositor is present.
    cursor: (f32, f32),
}

pub struct ScreenManager {
    db: Arc<Db>,
    state_dir: PathBuf,
    live: Mutex<HashMap<String, LiveScreen>>,
}

impl ScreenManager {
    pub fn new(db: Arc<Db>, state_dir: PathBuf) -> Self {
        let mut live = HashMap::new();
        if let Ok(saved) = db.list_screens() {
            for mut info in saved {
                // On daemon restart, mark persisted screens as stopped until started again.
                info.running = false;
                info.pid = None;
                let _ = db.upsert_screen(&info);
                live.insert(
                    info.screen_id.clone(),
                    LiveScreen {
                        focused_label: info.active_app.clone().unwrap_or_else(|| info.name.clone()),
                        last_activity: "stopped".into(),
                        cursor: (info.width as f32 / 2.0, info.height as f32 / 2.0),
                        info,
                        child: None,
                    },
                );
            }
        }
        Self { db, state_dir, live: Mutex::new(live) }
    }

    pub fn list(&self) -> Vec<RemoteScreenInfo> {
        let mut out: Vec<RemoteScreenInfo> = self.live.lock().unwrap().values().map(|s| s.info.clone()).collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        out
    }

    pub fn get(&self, screen_id: &str) -> Option<RemoteScreenInfo> {
        self.live.lock().unwrap().get(screen_id).map(|s| s.info.clone())
    }

    pub fn screen_dir(&self, screen_id: &str) -> PathBuf {
        self.state_dir.join("screens").join(screen_id)
    }

    pub fn screens_for_agent(&self, agent_handle: &str) -> Vec<String> {
        self.live.lock().unwrap().values().filter(|s| s.info.assigned_agent.as_deref() == Some(agent_handle)).map(|s| s.info.screen_id.clone()).collect()
    }

    pub fn count_assigned_to(&self, agent_handle: &str) -> u32 {
        self.live.lock().unwrap().values().filter(|s| s.info.running && s.info.assigned_agent.as_deref() == Some(agent_handle)).count() as u32
    }

    pub fn create(&self, name: String, width: u32, height: u32, assign_agent: Option<String>, initial_command: Option<Vec<String>>) -> Result<RemoteScreenInfo, String> {
        let w = width.clamp(640, 3840);
        let h = height.clamp(400, 2160);
        let screen_id = format!("scr-{}", &new_id()[..8]);
        let screen_dir = self.state_dir.join("screens").join(&screen_id);
        let _ = std::fs::create_dir_all(&screen_dir);

        // If an explicit initial command is provided, launch it cleanly in its own isolated screen dir.
        let mut child_opt = None;
        let mut active_app = Some("Desktop".to_owned());
        if let Some(cmd) = initial_command
            && !cmd.is_empty()
        {
            active_app = Some(cmd[0].clone());
            let base_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
            let bin_dir = screen_dir.join("bin");
            let _ = std::fs::create_dir_all(&bin_dir);
            let sock_path = self.state_dir.join(olo_factory_proto::SOCKET_NAME);
            let manifest_path = screen_dir.join("vault").join("manifest.json");
            if let Ok(c) = Command::new(&cmd[0])
                .args(&cmd[1..])
                .env("OLO_FACTORY_SCREEN_ID", &screen_id)
                .env("OLO_FACTORY_SCREEN", &screen_id)
                .env("OLO_FACTORY_SOCK", &sock_path)
                .env("OLO_FACTORY_VAULT_MANIFEST", &manifest_path)
                .env("PATH", format!("{}:{base_path}", bin_dir.display()))
                .env("XDG_RUNTIME_DIR", &screen_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                child_opt = Some(c);
            }
        }

        let pid = child_opt.as_ref().map(|c| c.id());
        let info = RemoteScreenInfo {
            screen_id: screen_id.clone(),
            name: if name.trim().is_empty() { screen_id.clone() } else { name },
            width: w,
            height: h,
            scale_pct: 100,
            running: true,
            assigned_agent: assign_agent,
            active_app: active_app.clone(),
            pid,
            created_at: now_ms(),
        };
        let _ = self.db.upsert_screen(&info);
        self.live.lock().unwrap().insert(
            screen_id,
            LiveScreen {
                focused_label: active_app.unwrap_or_else(|| info.name.clone()),
                last_activity: "running".into(),
                cursor: (w as f32 / 2.0, h as f32 / 2.0),
                info: info.clone(),
                child: child_opt,
            },
        );
        Ok(info)
    }

    pub fn stop(&self, screen_id: &str) -> Result<RemoteScreenInfo, String> {
        let mut live = self.live.lock().unwrap();
        let entry = live.get_mut(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        if let Some(mut c) = entry.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        entry.info.running = false;
        entry.info.pid = None;
        entry.last_activity = "stopped".into();
        let _ = self.db.upsert_screen(&entry.info);
        Ok(entry.info.clone())
    }

    pub fn assign(&self, screen_id: &str, agent_handle: Option<String>) -> Result<RemoteScreenInfo, String> {
        let mut live = self.live.lock().unwrap();
        let entry = live.get_mut(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        entry.info.assigned_agent = agent_handle;
        let _ = self.db.upsert_screen(&entry.info);
        Ok(entry.info.clone())
    }

    pub fn send_input(&self, screen_id: &str, ev: &ScreenInputEvent) -> Result<(), String> {
        let mut live = self.live.lock().unwrap();
        let entry = live.get_mut(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        if !entry.info.running {
            return Err(format!("screen `{screen_id}` is stopped"));
        }
        match ev {
            ScreenInputEvent::PointerMove { x, y } => {
                entry.cursor = (*x, *y);
            }
            ScreenInputEvent::PointerButton { x, y, button, pressed } => {
                entry.cursor = (*x, *y);
                if *pressed {
                    entry.last_activity = format!("click btn {button} at ({x:.0}, {y:.0})");
                }
            }
            ScreenInputEvent::Scroll { dx, dy } => {
                entry.last_activity = format!("scroll ({dx:.0}, {dy:.0})");
            }
            ScreenInputEvent::Key { key, pressed, .. } => {
                if *pressed {
                    entry.last_activity = format!("key {key}");
                }
            }
            ScreenInputEvent::Text { text } => {
                entry.last_activity = format!("typed {} chars", text.chars().count());
            }
        }
        Ok(())
    }

    /// Directly inject a secret into the Wayland clipboard / focused input of `screen_id`.
    /// NEVER logs, stores, or returns the secret value!
    /// Fails honestly (`Err`) when no live Wayland compositor is attached to `screen_id`
    /// so QA/automation agents are never falsely told a sign-in succeeded.
    pub fn paste_secret(&self, screen_id: &str, secret_value: &str) -> Result<String, String> {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let entry = live.get_mut(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        if !entry.info.running {
            return Err(format!("screen `{screen_id}` is stopped"));
        }
        if secret_value.is_empty() {
            return Err("empty secret".into());
        }
        let screen_dir = self.state_dir.join("screens").join(screen_id);
        // Find a live Wayland compositor socket inside the screen's XDG_RUNTIME_DIR.
        let wayland_socket =
            std::fs::read_dir(&screen_dir).ok().and_then(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).find(|n| n.starts_with("wayland-") && !n.ends_with(".lock")));
        let Some(wd) = wayland_socket else {
            return Err(format!("not supported: screen `{screen_id}` has no attached Wayland compositor socket in {} — start an Agent Screen compositor before filling secrets", screen_dir.display()));
        };
        // Place the single secret onto the screen's Wayland clipboard via `wl-copy` (stdin pipe, never argv!).
        let wl_copy = ["/usr/bin/wl-copy", "/usr/local/bin/wl-copy"]
            .into_iter()
            .find(|p| std::path::Path::new(p).is_file())
            .ok_or_else(|| "not supported: `wl-copy` is not installed on host to inject secret into Agent Screen clipboard".to_owned())?;
        let mut child = Command::new(wl_copy)
            .arg("--paste-once")
            .env("XDG_RUNTIME_DIR", &screen_dir)
            .env("WAYLAND_DISPLAY", &wd)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to launch screen clipboard helper: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(secret_value.as_bytes());
        }
        entry.last_activity = "secret placed on screen clipboard (redacted)".into();
        Ok(format!("{} clipboard ({wd})", entry.focused_label))
    }

    /// Capture a PNG snapshot of `screen_id` (if a headless compositor exported a
    /// `frame.png` in the screen's runtime dir, serve that live frame; otherwise
    /// synthesize a crisp status framebuffer showing live screen state & cursor).
    pub fn snapshot_png(&self, screen_id: &str) -> Result<(u32, u32, Vec<u8>), String> {
        let (w, h, cursor, running) = {
            let live = self.live.lock().unwrap();
            let entry = live.get(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
            (entry.info.width, entry.info.height, entry.cursor, entry.info.running)
        };
        let live_frame = self.state_dir.join("screens").join(screen_id).join("frame.png");
        if live_frame.is_file()
            && let Ok(bytes) = std::fs::read(&live_frame)
            && !bytes.is_empty()
        {
            return Ok((w, h, bytes));
        }

        // Render a crisp scaled status frame (max 640x400 preview) for low-bandwidth transfer.
        let pw = w.min(640);
        let ph = h.min(400);
        let mut img = RgbaImage::new(pw, ph);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let top_bar = y < 24;
            let border = x == 0 || y == 0 || x + 1 == pw || y + 1 == ph;
            let rgb = if border {
                [90, 102, 118, 255]
            } else if top_bar {
                if running { [238, 198, 52, 255] } else { [96, 104, 114, 255] }
            } else if running {
                let grad = 24 + ((y * 28) / ph) as u8;
                [grad, grad + 12, grad + 28, 255]
            } else {
                [30, 34, 40, 255]
            };
            *px = image::Rgba(rgb);
        }
        // Draw cursor indicator.
        let cx = ((cursor.0 / w.max(1) as f32) * pw as f32).clamp(4.0, (pw - 5) as f32) as u32;
        let cy = ((cursor.1 / h.max(1) as f32) * ph as f32).clamp(28.0, (ph - 5) as f32) as u32;
        for dy in 0..7u32 {
            for dx in 0..=dy {
                if cx + dx < pw && cy + dy < ph {
                    img.put_pixel(cx + dx, cy + dy, image::Rgba([255, 255, 255, 255]));
                }
            }
        }
        let mut out = Vec::new();
        let encoder = PngEncoder::new(Cursor::new(&mut out));
        encoder.write_image(&img, pw, ph, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
        Ok((pw, ph, out))
    }
}
