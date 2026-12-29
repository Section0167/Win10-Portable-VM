#![windows_subsystem = "windows"]

use std::fs::{self, File};
use std::io::Write;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use win10_stealth_shell::proto::{
    read_frame, write_frame, Sha256, BRIDGE_PORT, HANDSHAKE_KEY, MSG_CLIP_TEXT, MSG_FILE_ACK,
    MSG_FILE_CHUNK, MSG_FILE_END, MSG_FILE_START, MSG_HELLO, MSG_PING, MSG_PONG,
};
use win10_stealth_shell::win32::*;

const WM_APPLY_CLIP: UINT = WM_USER + 1;

struct Shared {
    hwnd: usize,
    pending_clip: Option<String>,
    last_hash: [u8; 32],
    out_tx: Option<std::sync::mpsc::Sender<(u8, Vec<u8>)>>,
}

static STATE: OnceLock<Mutex<Shared>> = OnceLock::new();

fn state() -> &'static Mutex<Shared> {
    STATE.get_or_init(|| {
        Mutex::new(Shared {
            hwnd: 0,
            pending_clip: None,
            last_hash: [0u8; 32],
            out_tx: None,
        })
    })
}

fn desktop_dir() -> PathBuf {
    if let Ok(up) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(up).join("Desktop");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(r"C:\Users\User\Desktop")
}

fn unique_dest(dir: &Path, raw_name: &str) -> PathBuf {
    // Sanitize filename to prevent path traversal
    let clean: String = raw_name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let clean = if clean.trim().is_empty() || clean == "." || clean == ".." {
        "dropped_file.bin".to_string()
    } else {
        clean
    };
    let first = dir.join(&clean);
    if !first.exists() {
        return first;
    }
    let stem = Path::new(&clean)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(&clean)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    for i in 1..1000 {
        let cand = if ext.is_empty() {
            dir.join(format!("{} ({})", stem, i))
        } else {
            dir.join(format!("{} ({}).{}", stem, i, ext))
        };
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{}_new", clean))
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if let Some(txt) = read_clipboard_text(hwnd) {
                let h = Sha256::digest(txt.as_bytes());
                let mut st = state().lock().unwrap();
                if h != st.last_hash {
                    st.last_hash = h;
                    if let Some(ref tx) = st.out_tx {
                        let _ = tx.send((MSG_CLIP_TEXT, txt.into_bytes()));
                    }
                }
            }
            0
        }
        WM_APPLY_CLIP => {
            let txt_opt = {
                let mut st = state().lock().unwrap();
                st.pending_clip.take()
            };
            if let Some(txt) = txt_opt {
                let h = Sha256::digest(txt.as_bytes());
                {
                    let mut st = state().lock().unwrap();
                    st.last_hash = h;
                }
                write_clipboard_text(hwnd, &txt);
            }
            0
        }
        WM_DESTROY => {
            RemoveClipboardFormatListener(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

struct IncomingFile {
    name: String,
    tmp_path: PathBuf,
    file: File,
    expected_sha: [u8; 32],
    hasher: Sha256,
}

fn net_loop() {
    let target = format!("10.0.2.2:{}", BRIDGE_PORT);
    loop {
        let stream = match TcpStream::connect_timeout(
            &target.parse().unwrap(),
            Duration::from_secs(2),
        ) {
            Ok(s) => s,
            Err(_) => {
                thread::sleep(Duration::from_millis(1500));
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

        let mut writer = match stream.try_clone() {
            Ok(w) => w,
            Err(_) => {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let mut reader = stream;

        if write_frame(&mut writer, MSG_HELLO, HANDSHAKE_KEY).is_err() {
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        match read_frame(&mut reader) {
            Ok((MSG_HELLO, ref p)) if p.as_slice() == HANDSHAKE_KEY => {}
            _ => {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        }

        let (tx, rx) = std::sync::mpsc::channel::<(u8, Vec<u8>)>();
        {
            let mut st = state().lock().unwrap();
            st.out_tx = Some(tx.clone());
        }

        let w_thread = thread::spawn(move || {
            while let Ok((mtype, payload)) = rx.recv() {
                if write_frame(&mut writer, mtype, &payload).is_err() {
                    break;
                }
            }
        });

        let mut incoming: Option<IncomingFile> = None;
        loop {
            match read_frame(&mut reader) {
                Ok((MSG_PING, _)) => {
                    let _ = tx.send((MSG_PONG, Vec::new()));
                }
                Ok((MSG_PONG, _)) => {}
                Ok((MSG_CLIP_TEXT, payload)) => {
                    if let Ok(txt) = String::from_utf8(payload) {
                        let hwnd_raw = {
                            let mut st = state().lock().unwrap();
                            st.pending_clip = Some(txt);
                            st.hwnd
                        };
                        if hwnd_raw != 0 {
                            unsafe {
                                PostMessageW(hwnd_raw as HWND, WM_APPLY_CLIP, 0, 0);
                            }
                        }
                    }
                }
                Ok((MSG_FILE_START, payload)) => {
                    if payload.len() >= 2 + 8 + 32 {
                        let nlen = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                        if payload.len() >= 2 + nlen + 8 + 32 {
                            let name = String::from_utf8_lossy(&payload[2..2 + nlen]).to_string();
                            let mut sha = [0u8; 32];
                            sha.copy_from_slice(&payload[2 + nlen + 8..2 + nlen + 40]);
                            let desk = desktop_dir();
                            let tmp_path = desk.join(format!(".qa_part_{}.tmp", std::process::id()));
                            if let Ok(file) = File::create(&tmp_path) {
                                incoming = Some(IncomingFile {
                                    name,
                                    tmp_path,
                                    file,
                                    expected_sha: sha,
                                    hasher: Sha256::new(),
                                });
                            }
                        }
                    }
                }
                Ok((MSG_FILE_CHUNK, payload)) => {
                    if let Some(ref mut inc) = incoming {
                        inc.hasher.update(&payload);
                        let _ = inc.file.write_all(&payload);
                    }
                }
                Ok((MSG_FILE_END, _)) => {
                    if let Some(mut inc) = incoming.take() {
                        let _ = inc.file.flush();
                        drop(inc.file);
                        let actual = inc.hasher.finalize();
                        let desk = desktop_dir();
                        if actual == inc.expected_sha {
                            let dest = unique_dest(&desk, &inc.name);
                            let saved_name = dest
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(&inc.name)
                                .to_string();
                            if fs::rename(&inc.tmp_path, &dest).is_ok() {
                                unsafe {
                                    let dw = wide(&desk.to_string_lossy());
                                    SHChangeNotify(
                                        SHCNE_UPDATEDIR,
                                        SHCNF_PATHW,
                                        dw.as_ptr() as *const _,
                                        std::ptr::null(),
                                    );
                                }
                                let mut ack = vec![0u8];
                                ack.extend_from_slice(saved_name.as_bytes());
                                let _ = tx.send((MSG_FILE_ACK, ack));
                            } else {
                                let _ = fs::remove_file(&inc.tmp_path);
                                let mut ack = vec![1u8];
                                ack.extend_from_slice(b"rename failed");
                                let _ = tx.send((MSG_FILE_ACK, ack));
                            }
                        } else {
                            let _ = fs::remove_file(&inc.tmp_path);
                            let mut ack = vec![1u8];
                            ack.extend_from_slice(b"sha256 mismatch");
                            let _ = tx.send((MSG_FILE_ACK, ack));
                        }
                    }
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    if tx.send((MSG_PING, Vec::new())).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        if let Some(inc) = incoming.take() {
            drop(inc.file);
            let _ = fs::remove_file(&inc.tmp_path);
        }
        {
            let mut st = state().lock().unwrap();
            st.out_tx = None;
        }
        drop(tx);
        let _ = w_thread.join();
        thread::sleep(Duration::from_millis(1200));
    }
}

fn main() {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = wide("AcerQuickAccessMsgWnd");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            wide("AcerQuickSvc").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        {
            let mut st = state().lock().unwrap();
            st.hwnd = hwnd as usize;
        }
        AddClipboardFormatListener(hwnd);

        thread::spawn(net_loop);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
