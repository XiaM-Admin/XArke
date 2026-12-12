//! Parent side of the PDF host: one hidden process per open preview, JSON lines in, frames out.
//!
//! All calls block; the preview's loader thread calls them, never the UI thread. A request past
//! the deadline kills the host, so a damaged PDF cannot wedge Quick Look.

#![allow(dead_code)] // find/links/meta are the host's next reading-layer features.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::pdf_host::{Event, HOST_ARG, Request};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OpenInfo {
    pub(crate) doc: u64,
    pub(crate) pages: u32,
    pub(crate) permissions: u32,
    pub(crate) user_permissions: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PageSize {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) rotation: i32,
    pub(crate) media: [f32; 4],
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CharBox {
    pub(crate) i: i32,
    pub(crate) u: u32,
    pub(crate) l: f32,
    pub(crate) t: f32,
    pub(crate) r: f32,
    pub(crate) b: f32,
    pub(crate) s: f32,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PageText {
    pub(crate) text: String,
    pub(crate) chars: Vec<CharBox>,
    pub(crate) page: PageSize,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct FindHit {
    pub(crate) index: i32,
    pub(crate) count: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LinkRect {
    pub(crate) rect: [f32; 4],
    pub(crate) quad: Option<[f32; 8]>,
    pub(crate) page: Option<u32>,
    pub(crate) uri: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Frame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum OpenError {
    Password,
    Format,
    Security,
    Engine(String),
    Host(String),
}

impl OpenError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Password => "password required or incorrect".into(),
            Self::Format => "not a PDF or a damaged PDF".into(),
            Self::Security => "the PDF uses an unsupported security handler".into(),
            Self::Engine(message) | Self::Host(message) => message.clone(),
        }
    }
}

pub(crate) struct Session {
    child: Child,
    stdin: ChildStdin,
    events: flume::Receiver<Event>,
    next_id: u64,
    pub(crate) doc: u64,
    pub(crate) pages: u32,
    pub(crate) permissions: u32,
    pub(crate) user_permissions: u32,
}

impl Session {
    pub(crate) fn open(path: &Path, password: Option<&str>) -> Result<Self, OpenError> {
        // First use downloads and publishes the pinned engine here, in the process that shows the
        // progress; the host then only verifies the cache it is handed. The caller is a background
        // thread (Quick Look, the preview pane, a thumbnail worker).
        crate::pdf_runtime::prepare()
            .map_err(|error| OpenError::Host(format!("cannot start the PDF engine: {error}")))?;
        let mut child = host_command()
            .map_err(|e| OpenError::Host(format!("cannot start the PDF engine: {e}")))?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .spawn()
            .map_err(|e| OpenError::Host(format!("cannot start the PDF engine: {e}")))?;
        crate::thumb_host::end_with_arke(&child, "PDF");
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(OpenError::Host("the PDF engine has no pipes".into()));
        };
        let (tx, events) = flume::unbounded::<Event>();
        std::thread::Builder::new()
            .name("pdf-host-read".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    // A test child runs inside libtest, which can print its own progress on the
                    // same line before the JSON; the production host writes bare lines.
                    let json = line
                        .find("{\"type\":")
                        .and_then(|start| serde_json::from_str::<Event>(&line[start..]).ok());
                    if let Some(event) = json
                        && tx.send(event).is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|e| OpenError::Host(format!("cannot read the PDF engine: {e}")))?;
        let mut session = Self {
            child,
            stdin,
            events,
            next_id: 1,
            doc: 0,
            pages: 0,
            permissions: 0,
            user_permissions: 0,
        };
        let info: OpenInfo = session
            .call(|id| Request::Open {
                id,
                path: path.to_string_lossy().into_owned(),
                password: password.map(str::to_string),
            })
            .map_err(|error| {
                let _ = session.child.kill();
                classify_open_error(&error)
            })?;
        session.doc = info.doc;
        session.pages = info.pages;
        session.permissions = info.permissions;
        session.user_permissions = info.user_permissions;
        Ok(session)
    }

    pub(crate) fn page_size(&mut self, page: u32) -> Result<PageSize, String> {
        let doc = self.doc;
        self.call(|id| Request::PageSize { id, doc, page })
    }

    pub(crate) fn render(
        &mut self,
        page: u32,
        width: u32,
        height: u32,
        rotate: i32,
    ) -> Result<Frame, String> {
        self.render_in(page, (width, height), None, rotate)
    }

    /// Renders `window` (`[x, y, w, h]` inside `page_box`) of a page laid out in `page_box`.
    pub(crate) fn render_window(
        &mut self,
        page: u32,
        page_box: (u32, u32),
        window: [u32; 4],
        rotate: i32,
    ) -> Result<Frame, String> {
        self.render_in(page, page_box, Some(window), rotate)
    }

    fn render_in(
        &mut self,
        page: u32,
        (width, height): (u32, u32),
        window: Option<[u32; 4]>,
        rotate: i32,
    ) -> Result<Frame, String> {
        let id = self.next_id();
        let request = Request::Render {
            id,
            doc: self.doc,
            page,
            width,
            height,
            window,
            rotate,
        };
        self.send(&request)?;
        let event = self.wait(id)?;
        match event {
            Event::Frame {
                path,
                width,
                height,
                stride,
                ..
            } => self.read_frame(&path, width, height, stride),
            Event::Response {
                ok: false, error, ..
            } => Err(error.unwrap_or_default()),
            _ => Err("the PDF engine sent no frame".into()),
        }
    }

    pub(crate) fn text(&mut self, page: u32) -> Result<PageText, String> {
        let doc = self.doc;
        self.call(|id| Request::Text { id, doc, page })
    }

    pub(crate) fn find(
        &mut self,
        page: u32,
        query: &str,
        match_case: bool,
        whole_word: bool,
        start: i32,
    ) -> Result<FindHit, String> {
        let doc = self.doc;
        self.call(|id| Request::Find {
            id,
            doc,
            page,
            query: query.to_string(),
            match_case,
            whole_word,
            start,
        })
    }

    pub(crate) fn links(&mut self, page: u32) -> Result<Vec<LinkRect>, String> {
        let doc = self.doc;
        self.call(|id| Request::Links { id, doc, page })
    }

    pub(crate) fn outline(&mut self) -> Result<Vec<crate::pdfium::OutlineItem>, String> {
        let doc = self.doc;
        self.call(|id| Request::Outline { id, doc })
    }

    pub(crate) fn page_labels(&mut self) -> Result<Vec<String>, String> {
        let doc = self.doc;
        self.call(|id| Request::PageLabels { id, doc })
    }

    pub(crate) fn meta(&mut self) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let doc = self.doc;
        self.call(|id| Request::Meta { id, doc })
    }

    pub(crate) fn close(mut self) {
        let id = self.next_id();
        let doc = self.doc;
        let _ = self.send(&Request::Close { id, doc });
        let _ = self.response(id);
        let id = self.next_id();
        let _ = self.send(&Request::Shutdown { id });
        let _ = self.response(id);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn call<T: DeserializeOwned>(
        &mut self,
        request: impl FnOnce(u64) -> Request,
    ) -> Result<T, String> {
        let id = self.next_id();
        let request = request(id);
        self.send(&request)?;
        let event = self.wait(id)?;
        match event {
            Event::Response {
                ok: true, result, ..
            } => {
                let value = result.unwrap_or(serde_json::Value::Null);
                serde_json::from_value(value).map_err(|e| format!("bad PDF engine reply: {e}"))
            }
            Event::Response {
                ok: false, error, ..
            } => Err(error.unwrap_or_default()),
            Event::Frame { .. } => Err("the PDF engine sent an unexpected frame".into()),
        }
    }

    fn send(&mut self, request: &Request) -> Result<(), String> {
        let mut line = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .and_then(|()| self.stdin.flush())
            .map_err(|e| {
                let _ = self.child.kill();
                format!("the PDF engine stopped: {e}")
            })
    }

    fn wait(&mut self, id: u64) -> Result<Event, String> {
        loop {
            match self.events.recv_timeout(TIMEOUT) {
                Ok(event) => match event_id(&event) {
                    Some(event_id) if event_id == id => return Ok(event),
                    _ => continue,
                },
                Err(flume::RecvTimeoutError::Timeout) => {
                    let _ = self.child.kill();
                    return Err("the PDF engine took too long".into());
                }
                Err(flume::RecvTimeoutError::Disconnected) => {
                    return Err("the PDF engine exited unexpectedly".into());
                }
            }
        }
    }

    fn response(&mut self, id: u64) -> Result<serde_json::Value, String> {
        match self.wait(id)? {
            Event::Response {
                ok: true, result, ..
            } => Ok(result.unwrap_or_default()),
            Event::Response {
                ok: false, error, ..
            } => Err(error.unwrap_or_default()),
            Event::Frame { .. } => Err("the PDF engine sent an unexpected frame".into()),
        }
    }

    fn read_frame(
        &self,
        path: &str,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Frame, String> {
        let path = PathBuf::from(path);
        let root = std::env::temp_dir().join("arke-pdf-frames");
        if path.parent() != Some(root.as_path()) {
            let _ = std::fs::remove_file(&path);
            return Err("the PDF engine returned a frame outside its folder".into());
        }
        let result = std::fs::read(&path).map_err(|e| format!("read frame: {e}"));
        let _ = std::fs::remove_file(&path);
        let mut pixels = result?;
        if pixels.len() != (stride as usize) * (height as usize) {
            return Err("the PDF engine returned a short frame".into());
        }
        // PDFium gives BGRA; GPUI's image pipeline wants RGBA.
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok(Frame {
            width,
            height,
            pixels,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn event_id(event: &Event) -> Option<u64> {
    match event {
        Event::Response { id, .. } | Event::Frame { id, .. } => Some(*id),
    }
}

fn classify_open_error(error: &str) -> OpenError {
    if let Some(rest) = error.strip_prefix("password:") {
        let _ = rest;
        OpenError::Password
    } else if let Some(rest) = error.strip_prefix("format:") {
        let _ = rest;
        OpenError::Format
    } else if let Some(rest) = error.strip_prefix("security:") {
        let _ = rest;
        OpenError::Security
    } else if let Some(rest) = error.strip_prefix("engine:") {
        OpenError::Engine(rest.trim().to_string())
    } else {
        OpenError::Host(error.to_string())
    }
}

fn host_command() -> std::io::Result<Command> {
    if let Some(exe) = std::env::var_os("ARKE_PDF_HOST_EXE") {
        let mut command = Command::new(exe);
        command.arg(HOST_ARG);
        return Ok(command);
    }
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    if cfg!(test) {
        command
            .args([
                "pdf_host::tests::host_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_PDF_HOST_CHILD", "1");
    } else {
        command.arg(HOST_ARG);
    }
    Ok(command)
}

/// Copies the document metadata map into a stable struct for the properties panel.
#[allow(dead_code)]
pub(crate) fn meta_summary(
    map: &serde_json::Map<String, serde_json::Value>,
) -> HashMap<String, String> {
    map.iter()
        .map(|(key, value)| {
            let text = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            (key.clone(), text)
        })
        .collect()
}

/// PDF permission bit 5 (copy); when clear, the document forbids copying text.
pub(crate) fn can_copy(user_permissions: u32) -> bool {
    user_permissions & 0x10 != 0
}
