#![windows_subsystem = "windows"]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use win10_stealth_shell::proto::{
    read_frame, write_frame, Sha256, BRIDGE_PORT, HANDSHAKE_KEY, MSG_CLIP_TEXT, MSG_FILE_ACK,
    MSG_FILE_CHUNK, MSG_FILE_END, MSG_FILE_START, MSG_HELLO, MSG_PING, MSG_PONG,
};
use win10_stealth_shell::qmp::QmpClient;
use win10_stealth_shell::vnc::{vk_to_keysym, VncClient};
use win10_stealth_shell::win32::*;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const TOOLBAR_H: i32 = 42;
const STATUS_H: i32 = 26;

const WM_VNC_FRAME: UINT = WM_USER + 10;
const WM_APPLY_HOST_CLIP: UINT = WM_USER + 11;
const WM_STATUS_UPDATE: UINT = WM_USER + 12;

// Menu & Toolbar command IDs
const CMD_POWER_TOGGLE: usize = 1001;
const CMD_PAUSE_TOGGLE: usize = 1002;
const CMD_RESTART: usize = 1003;
const CMD_FORCE_OFF: usize = 1004;
const CMD_SNAP_TAKE: usize = 1005;
const CMD_SNAP_REVERT: usize = 1006;
const CMD_SNAP_LIST: usize = 1007;
const CMD_SNAP_DELETE: usize = 1008;
const CMD_CLIP_TOGGLE: usize = 1009;
const CMD_SEND_FILE: usize = 1010;
const CMD_CTRL_ALT_DEL: usize = 1011;
const CMD_SCREENSHOT: usize = 1012;
const CMD_OBS_TOGGLE: usize = 1013;
const CMD_VIEW_FIT: usize = 1014;
const CMD_VIEW_1TO1: usize = 1015;
const CMD_FULLSCREEN: usize = 1016;
const CMD_VIEW_LOG: usize = 1017;
const CMD_MIC_CHECK: usize = 1018;
const CMD_ABOUT: usize = 1019;
const CMD_EXIT: usize = 1020;

#[derive(Clone, Copy)]
struct ToolBtn {
    id: usize,
    label: &'static str,
    width: i32,
    sep_after: bool,
}

const BUTTONS: &[ToolBtn] = &[
    ToolBtn { id: CMD_POWER_TOGGLE, label: "Power", width: 72, sep_after: false },
    ToolBtn { id: CMD_PAUSE_TOGGLE, label: "Pause", width: 66, sep_after: false },
    ToolBtn { id: CMD_RESTART, label: "Restart", width: 64, sep_after: false },
    ToolBtn { id: CMD_FORCE_OFF, label: "Kill", width: 46, sep_after: true },
    ToolBtn { id: CMD_SNAP_TAKE, label: "+Snap", width: 60, sep_after: false },
    ToolBtn { id: CMD_SNAP_REVERT, label: "Revert", width: 60, sep_after: false },
    ToolBtn { id: CMD_SNAP_LIST, label: "Snaps", width: 58, sep_after: true },
    ToolBtn { id: CMD_CLIP_TOGGLE, label: "Clip:ON", width: 70, sep_after: false },
    ToolBtn { id: CMD_SEND_FILE, label: "Send File", width: 76, sep_after: false },
    ToolBtn { id: CMD_CTRL_ALT_DEL, label: "Ctrl+Alt+Del", width: 92, sep_after: false },
    ToolBtn { id: CMD_SCREENSHOT, label: "Shot", width: 52, sep_after: false },
    ToolBtn { id: CMD_OBS_TOGGLE, label: "OBS Cam", width: 74, sep_after: true },
    ToolBtn { id: CMD_VIEW_FIT, label: "Fit", width: 44, sep_after: false },
    ToolBtn { id: CMD_FULLSCREEN, label: "Fullscreen", width: 78, sep_after: false },
    ToolBtn { id: CMD_VIEW_LOG, label: "Log", width: 44, sep_after: false },
];

struct SavedPlacement {
    style: i32,
    rect: RECT,
}

struct AppState {
    hwnd: usize,
    job_handle: usize,
    base_dir: PathBuf,
    qemu_child: Option<Child>,
    obs_child: Option<Child>,
    vnc: Option<VncClient>,
    vnc_port: u16,
    qmp_port: u16,
    vm_running: bool,
    vm_paused: bool,
    clip_enabled: bool,
    fit_mode: bool,
    fullscreen: bool,
    saved_place: Option<SavedPlacement>,
    menu_handle: usize,
    hover_btn: usize,
    mouse_mask: u8,
    tracking_mouse: bool,
    bridge_connected: bool,
    bridge_tx: Option<std::sync::mpsc::Sender<(u8, Vec<u8>)>>,
    pending_host_clip: Option<String>,
    last_clip_hash: [u8; 32],
    status_msg: String,
    qemu_log: Vec<String>,
    font_ui: usize,
    font_small: usize,
    viewport_rect: RECT,
}

static APP: OnceLock<Mutex<AppState>> = OnceLock::new();

fn app() -> &'static Mutex<AppState> {
    APP.get().expect("APP initialized")
}

fn find_free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(5910)
}

fn timestamp_tag() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{}", secs)
}

fn base_dir_from_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    exe.parent().unwrap_or(Path::new(".")).to_path_buf()
}

fn set_status(msg: impl Into<String>) {
    let hwnd_raw = {
        let mut st = app().lock().unwrap();
        st.status_msg = msg.into();
        st.hwnd
    };
    if hwnd_raw != 0 {
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_STATUS_UPDATE, 0, 0);
        }
    }
}

fn append_log(line: String) {
    let mut st = app().lock().unwrap();
    if st.qemu_log.len() >= 300 {
        st.qemu_log.remove(0);
    }
    st.qemu_log.push(line);
}

fn start_vm() -> Result<(), String> {
    let (base_dir, hwnd_raw) = {
        let mut st = app().lock().unwrap();
        if let Some(ref mut ch) = st.qemu_child {
            if ch.try_wait().ok().flatten().is_none() {
                return Err("VM is already running".into());
            }
        }
        st.qemu_child = None;
        st.qemu_log.clear();
        (st.base_dir.clone(), st.hwnd)
    };

    let qemu_exe = base_dir.join("runtime").join("qemu-system-x86_64.exe");
    let disk = base_dir.join("data").join("Win10.qcow2");
    let vars = base_dir.join("data").join("OVMF_VARS.fd");
    let margs_path = base_dir.join("machine.args");
    if !qemu_exe.exists() || !disk.exists() || !vars.exists() || !margs_path.exists() {
        return Err(format!("Missing VM files in {}", base_dir.display()));
    }

    // Check exclusive lock on Win10.qcow2 so we never launch duplicate instances
    if fs::OpenOptions::new().read(true).write(true).open(&disk).is_err() {
        return Err("Win10.qcow2 is already locked by another QEMU instance.".into());
    }

    let raw_args = fs::read_to_string(&margs_path).map_err(|e| format!("machine.args: {e}"))?;
    let mut args: Vec<String> = raw_args
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|l| {
            if let Some(rest) = l.strip_prefix("hda-output,") {
                format!("hda-duplex,{}", rest)
            } else {
                l.to_string()
            }
        })
        .collect();

    let vnc_port = find_free_port();
    let vnc_display = if vnc_port >= 5900 {
        format!("127.0.0.1:{}", vnc_port - 5900)
    } else {
        // Fallback explicit port >= 5900
        let mut p = 5920u16;
        while TcpListener::bind(("127.0.0.1", p)).is_err() && p < 6100 {
            p += 1;
        }
        format!("127.0.0.1:{}", p - 5900)
    };
    let actual_vnc_port: u16 = 5900
        + vnc_display
            .split(':')
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(20);
    let qmp_port = find_free_port();

    let use_snapshot = std::env::args().any(|a| a == "--snapshot");
    args.extend([
        "-drive".into(),
        "if=pflash,format=raw,unit=1,file=data/OVMF_VARS.fd".into(),
        "-drive".into(),
        "if=none,id=disk,format=qcow2,file=data/Win10.qcow2,cache=writeback,l2-cache-size=32M,discard=unmap,detect-zeroes=unmap".into(),
        "-device".into(),
        "ide-hd,drive=disk,bus=ide.0,model=KINGSTON OM8PGP4256Q-AA,serial=50026B7784A19C02,rotation_rate=1".into(),
        "-boot".into(),
        "order=c".into(),
        "-audiodev".into(),
        "dsound,id=sound".into(),
        "-display".into(),
        format!("vnc={}", vnc_display),
        "-qmp".into(),
        format!("tcp:127.0.0.1:{},server=on,wait=off", qmp_port),
    ]);
    if use_snapshot {
        args.push("-snapshot".into());
    }

    let mut child = Command::new(&qemu_exe)
        .current_dir(&base_dir)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn QEMU: {e}"))?;

    let job_h = app().lock().unwrap().job_handle;
    unsafe {
        assign_raw_handle_to_job(job_h, child.as_raw_handle() as *mut _);
    }

    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || {
            let r = BufReader::new(stderr);
            for line in r.lines().flatten() {
                append_log(line);
            }
        });
    }
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let r = BufReader::new(stdout);
            for line in r.lines().flatten() {
                append_log(line);
            }
        });
    }

    let vnc = VncClient::spawn(
        actual_vnc_port,
        Box::new(move || {
            if hwnd_raw != 0 {
                unsafe {
                    PostMessageW(hwnd_raw as HWND, WM_VNC_FRAME, 0, 0);
                }
            }
        }),
    );

    {
        let mut st = app().lock().unwrap();
        st.qemu_child = Some(child);
        st.vnc = Some(vnc);
        st.vnc_port = actual_vnc_port;
        st.qmp_port = qmp_port;
        st.vm_running = true;
        st.vm_paused = false;
        st.status_msg = "Booting Windows 10 Stealth VM (1C/8T Celeron 5205U)...".into();
    }

    if hwnd_raw != 0 {
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_STATUS_UPDATE, 0, 0);
        }
    }
    Ok(())
}

fn with_qmp<F>(f: F) -> Result<String, String>
where
    F: FnOnce(&mut QmpClient) -> Result<String, String>,
{
    let port = {
        let st = app().lock().unwrap();
        if !st.vm_running {
            return Err("VM is not running".into());
        }
        st.qmp_port
    };
    let mut client = QmpClient::connect(port)?;
    f(&mut client)
}

fn bridge_server_loop() {
    let listener = match TcpListener::bind(("127.0.0.1", BRIDGE_PORT)) {
        Ok(l) => l,
        Err(_) => return,
    };

    for conn in listener.incoming().flatten() {
        let _ = conn.set_nodelay(true);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = conn.set_write_timeout(Some(Duration::from_secs(10)));

        let mut reader = conn;
        let mut writer = match reader.try_clone() {
            Ok(w) => w,
            Err(_) => continue,
        };

        // Handshake
        match read_frame(&mut reader) {
            Ok((MSG_HELLO, ref p)) if p.as_slice() == HANDSHAKE_KEY => {
                if write_frame(&mut writer, MSG_HELLO, HANDSHAKE_KEY).is_err() {
                    continue;
                }
            }
            _ => continue,
        }

        let (tx, rx) = std::sync::mpsc::channel::<(u8, Vec<u8>)>();
        {
            let mut st = app().lock().unwrap();
            st.bridge_tx = Some(tx.clone());
            st.bridge_connected = true;
        }
        set_status("Guest Bridge connected (Clipboard + Drag & Drop ready)");

        let w_thread = thread::spawn(move || {
            while let Ok((mtype, payload)) = rx.recv() {
                if write_frame(&mut writer, mtype, &payload).is_err() {
                    break;
                }
            }
        });

        loop {
            match read_frame(&mut reader) {
                Ok((MSG_PING, _)) => {
                    let _ = tx.send((MSG_PONG, Vec::new()));
                }
                Ok((MSG_PONG, _)) => {}
                Ok((MSG_CLIP_TEXT, payload)) => {
                    if let Ok(txt) = String::from_utf8(payload) {
                        let (enabled, hwnd_raw) = {
                            let mut st = app().lock().unwrap();
                            if st.clip_enabled {
                                st.pending_host_clip = Some(txt);
                            }
                            (st.clip_enabled, st.hwnd)
                        };
                        if enabled && hwnd_raw != 0 {
                            unsafe {
                                PostMessageW(hwnd_raw as HWND, WM_APPLY_HOST_CLIP, 0, 0);
                            }
                        }
                    }
                }
                Ok((MSG_FILE_ACK, payload)) => {
                    if !payload.is_empty() {
                        let ok = payload[0] == 0;
                        let info = String::from_utf8_lossy(&payload[1..]).to_string();
                        if ok {
                            set_status(format!("Transferred to VM Desktop: {} (SHA-256 OK)", info));
                        } else {
                            set_status(format!("Transfer failed: {}", info));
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

        {
            let mut st = app().lock().unwrap();
            st.bridge_tx = None;
            st.bridge_connected = false;
        }
        set_status("Guest Bridge disconnected");
        drop(tx);
        let _ = w_thread.join();
    }
}

fn send_files_to_guest(paths: Vec<PathBuf>) {
    let tx_opt = {
        let st = app().lock().unwrap();
        st.bridge_tx.clone()
    };
    let Some(tx) = tx_opt else {
        set_status("Guest Bridge not connected yet (wait until Windows Desktop loads)");
        return;
    };

    thread::spawn(move || {
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin")
                .to_string();
            set_status(format!("Sending {} to VM Desktop...", fname));

            // Compute SHA-256 and size first
            let Ok(mut f) = File::open(&path) else {
                set_status(format!("Cannot open {}", fname));
                continue;
            };
            let size = f.metadata().map(|m| m.len()).unwrap_or(0);
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(_) => break,
                }
            }
            let sha = hasher.finalize();

            // Send FILE_START
            let nb = fname.as_bytes();
            let mut start_payload = Vec::with_capacity(2 + nb.len() + 8 + 32);
            start_payload.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            start_payload.extend_from_slice(nb);
            start_payload.extend_from_slice(&size.to_le_bytes());
            start_payload.extend_from_slice(&sha);
            if tx.send((MSG_FILE_START, start_payload)).is_err() {
                set_status("Bridge disconnected during file transfer");
                return;
            }

            // Stream chunks
            if let Ok(mut f2) = File::open(&path) {
                loop {
                    match f2.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx.send((MSG_FILE_CHUNK, buf[..n].to_vec())).is_err() {
                                set_status("Bridge disconnected during file transfer");
                                return;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            let _ = tx.send((MSG_FILE_END, Vec::new()));
        }
    });
}

fn take_screenshot() {
    let base_dir = {
        let st = app().lock().unwrap();
        st.base_dir.clone()
    };
    let desktop = std::env::var("USERPROFILE")
        .map(|u| PathBuf::from(u).join("Desktop"))
        .unwrap_or_else(|_| base_dir.clone());
    let tag = timestamp_tag();
    let ppm = std::env::temp_dir().join(format!("vm_shot_{}.ppm", tag));
    let png = desktop.join(format!("Win10-VM-Shot-{}.png", tag));
    let ppm_str = ppm.to_string_lossy().to_string();
    let png_str = png.to_string_lossy().to_string();
    let ffmpeg = {
        let rt = base_dir.join("runtime").join("ffmpeg.exe");
        if rt.exists() { rt } else { base_dir.join("ffmpeg.exe") }
    };

    thread::spawn(move || {
        match with_qmp(|q| q.screendump(&ppm_str)) {
            Ok(_) => {
                if ffmpeg.exists() {
                    let ok = Command::new(&ffmpeg)
                        .args(["-y", "-loglevel", "error", "-i", &ppm_str, &png_str])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok {
                        let _ = fs::remove_file(&ppm);
                        set_status(format!("Screenshot saved: {}", png.display()));
                        return;
                    }
                }
                let fallback = desktop.join(format!("Win10-VM-Shot-{}.ppm", tag));
                let _ = fs::rename(&ppm, &fallback);
                set_status(format!("Screenshot saved: {}", fallback.display()));
            }
            Err(e) => set_status(format!("Screenshot failed: {}", e)),
        }
    });
}

fn toggle_obs_cam() {
    let mut st = app().lock().unwrap();
    if let Some(mut ch) = st.obs_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
        st.status_msg = "OBS Virtual Cam stream stopped".into();
        let hwnd = st.hwnd;
        drop(st);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_STATUS_UPDATE, 0, 0); }
        }
        return;
    }
    let ffmpeg = {
        let rt = st.base_dir.join("runtime").join("ffmpeg.exe");
        if rt.exists() { rt } else { st.base_dir.join("ffmpeg.exe") }
    };
    if !ffmpeg.exists() {
        st.status_msg = "ffmpeg.exe not found in VM folder".into();
        return;
    }
    // Stream OBS Virtual Camera over local TCP (matches Send-OBS.cmd -> guest 10.0.2.2:49673)
    let res = Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel", "warning",
            "-f", "dshow",
            "-rtbufsize", "32M",
            "-i", "video=OBS Virtual Camera",
            "-an",
            "-vf", "fps=15,scale=640:360:force_original_aspect_ratio=decrease,pad=640:360:(ow-iw)/2:(oh-ih)/2,format=nv12",
            "-pix_fmt", "nv12",
            "-f", "rawvideo",
            "tcp://127.0.0.1:49673?listen=1&listen_timeout=120000",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match res {
        Ok(ch) => {
            unsafe {
                assign_raw_handle_to_job(st.job_handle, ch.as_raw_handle() as *mut _);
            }
            st.obs_child = Some(ch);
            st.status_msg = "OBS Virtual Cam streaming (tcp://127.0.0.1:49673 -> guest)".into();
        }
        Err(e) => {
            st.status_msg = format!("OBS Cam failed: {}", e);
        }
    }
    let hwnd = st.hwnd;
    drop(st);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_STATUS_UPDATE, 0, 0); }
    }
}

fn calc_button_rects() -> Vec<(usize, RECT)> {
    let mut out = Vec::with_capacity(BUTTONS.len());
    let mut x = 8;
    for b in BUTTONS {
        let rc = RECT {
            left: x,
            top: 6,
            right: x + b.width,
            bottom: TOOLBAR_H - 6,
        };
        out.push((b.id, rc));
        x += b.width + 5;
        if b.sep_after {
            x += 10;
        }
    }
    out
}

fn calc_viewport(client: RECT, fullscreen: bool, fb_w: u32, fb_h: u32, fit_mode: bool) -> RECT {
    let top = if fullscreen { 0 } else { TOOLBAR_H };
    let bottom = if fullscreen {
        client.bottom
    } else {
        (client.bottom - STATUS_H).max(top)
    };
    let avail_w = (client.right - client.left).max(1);
    let avail_h = (bottom - top).max(1);
    if fb_w == 0 || fb_h == 0 {
        return RECT {
            left: 0,
            top,
            right: avail_w,
            bottom,
        };
    }
    if !fit_mode && avail_w >= fb_w as i32 && avail_h >= fb_h as i32 {
        let dx = (avail_w - fb_w as i32) / 2;
        let dy = top + (avail_h - fb_h as i32) / 2;
        return RECT {
            left: dx,
            top: dy,
            right: dx + fb_w as i32,
            bottom: dy + fb_h as i32,
        };
    }
    let scale_w = avail_w as f64 / fb_w as f64;
    let scale_h = avail_h as f64 / fb_h as f64;
    let scale = scale_w.min(scale_h);
    let dw = ((fb_w as f64) * scale).round() as i32;
    let dh = ((fb_h as f64) * scale).round() as i32;
    let left = (avail_w - dw) / 2;
    let vtop = top + (avail_h - dh) / 2;
    RECT {
        left,
        top: vtop,
        right: left + dw,
        bottom: vtop + dh,
    }
}

unsafe fn toggle_fullscreen(hwnd: HWND) {
    let mut st = app().lock().unwrap();
    if !st.fullscreen {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect);
        st.saved_place = Some(SavedPlacement { style, rect });
        st.fullscreen = true;
        drop(st);

        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
            rcMonitor: RECT::default(),
            rcWork: RECT::default(),
            dwFlags: 0,
        };
        GetMonitorInfoW(mon, &mut mi);
        SetMenu(hwnd, std::ptr::null_mut());
        SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE) as i32);
        SetWindowPos(
            hwnd,
            HWND_TOP,
            mi.rcMonitor.left,
            mi.rcMonitor.top,
            mi.rcMonitor.right - mi.rcMonitor.left,
            mi.rcMonitor.bottom - mi.rcMonitor.top,
            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
    } else {
        st.fullscreen = false;
        let saved = st.saved_place.take();
        let menu = st.menu_handle as HMENU;
        drop(st);

        SetMenu(hwnd, menu);
        if let Some(sp) = saved {
            SetWindowLongW(hwnd, GWL_STYLE, sp.style);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                sp.rect.left,
                sp.rect.top,
                sp.rect.right - sp.rect.left,
                sp.rect.bottom - sp.rect.top,
                SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
        }
    }
    InvalidateRect(hwnd, std::ptr::null(), 0);
}

unsafe fn open_send_files_dialog(hwnd: HWND) {
    let mut buf = vec![0u16; 32768];
    let filter = wide("All Files (*.*)\0*.*\0\0");
    let title = wide("Select file(s) to send to VM Desktop");
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as DWORD;
    ofn.hwndOwner = hwnd;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as DWORD;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;

    if GetOpenFileNameW(&mut ofn) != 0 {
        let mut parts = Vec::new();
        let mut i = 0usize;
        while i < buf.len() {
            let start = i;
            while i < buf.len() && buf[i] != 0 {
                i += 1;
            }
            if i == start {
                break;
            }
            parts.push(String::from_utf16_lossy(&buf[start..i]));
            i += 1;
        }
        let paths: Vec<PathBuf> = if parts.len() == 1 {
            vec![PathBuf::from(&parts[0])]
        } else if parts.len() > 1 {
            let dir = PathBuf::from(&parts[0]);
            parts[1..].iter().map(|f| dir.join(f)).collect()
        } else {
            Vec::new()
        };
        if !paths.is_empty() {
            send_files_to_guest(paths);
        }
    }
}

fn parse_snapshot_names(info: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in info.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("List of") || t.starts_with("ID ") || t.starts_with("--") {
            continue;
        }
        let cols: Vec<&str> = t.split_whitespace().collect();
        if cols.len() >= 2 && cols[0].chars().all(|c| c.is_ascii_digit()) {
            names.push(cols[1].to_string());
        }
    }
    names
}

unsafe fn handle_command(hwnd: HWND, id: usize) {
    match id {
        CMD_POWER_TOGGLE => {
            let running = app().lock().unwrap().vm_running;
            if !running {
                if let Err(e) = start_vm() {
                    MessageBoxW(hwnd, wide(&e).as_ptr(), wide("Win10 Stealth VM").as_ptr(), MB_OK | MB_ICONERROR);
                }
            } else {
                set_status("Sending ACPI Shut Down to Windows...");
                thread::spawn(|| match with_qmp(|q| q.system_powerdown()) {
                    Ok(_) => set_status("ACPI Shut Down sent (Windows is shutting down cleanly...)"),
                    Err(e) => set_status(format!("Shutdown error: {}", e)),
                });
            }
        }
        CMD_PAUSE_TOGGLE => {
            let paused = app().lock().unwrap().vm_paused;
            thread::spawn(move || {
                let res = if paused {
                    with_qmp(|q| q.cont())
                } else {
                    with_qmp(|q| q.stop())
                };
                match res {
                    Ok(_) => {
                        app().lock().unwrap().vm_paused = !paused;
                        set_status(if paused { "VM Resumed" } else { "VM Paused" });
                    }
                    Err(e) => set_status(format!("Pause/Resume error: {}", e)),
                }
            });
        }
        CMD_RESTART => {
            set_status("Restarting VM...");
            thread::spawn(|| match with_qmp(|q| q.system_reset()) {
                Ok(_) => set_status("VM Reset sent"),
                Err(e) => set_status(format!("Restart error: {}", e)),
            });
        }
        CMD_FORCE_OFF => {
            let r = MessageBoxW(
                hwnd,
                wide("Force power off immediately? Unsaved data inside Windows may be lost.\n(Use Shutdown for clean ACPI power off.)").as_ptr(),
                wide("Force Power Off").as_ptr(),
                MB_YESNO | MB_ICONWARNING,
            );
            if r == IDYES {
                thread::spawn(|| {
                    let _ = with_qmp(|q| q.quit());
                    let mut st = app().lock().unwrap();
                    if let Some(mut ch) = st.qemu_child.take() {
                        let _ = ch.kill();
                        let _ = ch.wait();
                    }
                    if let Some(v) = st.vnc.take() {
                        v.stop();
                    }
                    st.vm_running = false;
                    st.vm_paused = false;
                    drop(st);
                    set_status("VM powered off");
                });
            }
        }
        CMD_SNAP_TAKE => {
            let name = format!("snap-{}", timestamp_tag());
            set_status(format!("Saving snapshot '{}' (please wait)...", name));
            thread::spawn(move || match with_qmp(|q| q.hmp(&format!("savevm {}", name))) {
                Ok(out) => {
                    if out.trim().is_empty() {
                        set_status(format!("Snapshot '{}' saved!", name));
                    } else {
                        set_status(format!("Snapshot '{}': {}", name, out.trim()));
                    }
                }
                Err(e) => set_status(format!("Snapshot failed: {}", e)),
            });
        }
        CMD_SNAP_REVERT => {
            thread::spawn(move || match with_qmp(|q| q.hmp("info snapshots")) {
                Ok(info) => {
                    let snaps = parse_snapshot_names(&info);
                    if let Some(last) = snaps.last() {
                        set_status(format!("Reverting to snapshot '{}'...", last));
                        match with_qmp(|q| q.hmp(&format!("loadvm {}", last))) {
                            Ok(_) => set_status(format!("Reverted to snapshot '{}'", last)),
                            Err(e) => set_status(format!("Revert failed: {}", e)),
                        }
                    } else {
                        set_status("No snapshots found. Click '+Snap' first.");
                    }
                }
                Err(e) => set_status(format!("Snapshot query failed: {}", e)),
            });
        }
        CMD_SNAP_LIST => {
            let text = match with_qmp(|q| q.hmp("info snapshots")) {
                Ok(s) if !s.trim().is_empty() => s,
                Ok(_) => "No snapshots stored in Win10.qcow2 yet.\nUse '+Snap' on the toolbar to create one.".into(),
                Err(e) => format!("Cannot query snapshots: {}", e),
            };
            MessageBoxW(hwnd, wide(&text).as_ptr(), wide("VM Snapshots").as_ptr(), MB_OK | MB_ICONINFORMATION);
        }
        CMD_SNAP_DELETE => {
            thread::spawn(move || match with_qmp(|q| q.hmp("info snapshots")) {
                Ok(info) => {
                    let snaps = parse_snapshot_names(&info);
                    if let Some(last) = snaps.last() {
                        match with_qmp(|q| q.hmp(&format!("delvm {}", last))) {
                            Ok(_) => set_status(format!("Deleted snapshot '{}'", last)),
                            Err(e) => set_status(format!("Delete failed: {}", e)),
                        }
                    } else {
                        set_status("No snapshots to delete");
                    }
                }
                Err(e) => set_status(format!("Snapshot query failed: {}", e)),
            });
        }
        CMD_CLIP_TOGGLE => {
            let now = {
                let mut st = app().lock().unwrap();
                st.clip_enabled = !st.clip_enabled;
                st.clip_enabled
            };
            set_status(if now {
                "Shared Clipboard: ON (2-way Host <-> Guest)"
            } else {
                "Shared Clipboard: OFF"
            });
        }
        CMD_SEND_FILE => open_send_files_dialog(hwnd),
        CMD_CTRL_ALT_DEL => {
            thread::spawn(|| match with_qmp(|q| q.send_ctrl_alt_del()) {
                Ok(_) => set_status("Sent Ctrl+Alt+Del to Guest"),
                Err(e) => set_status(format!("Ctrl+Alt+Del error: {}", e)),
            });
        }
        CMD_SCREENSHOT => take_screenshot(),
        CMD_OBS_TOGGLE => toggle_obs_cam(),
        CMD_VIEW_FIT => {
            let now = {
                let mut st = app().lock().unwrap();
                st.fit_mode = !st.fit_mode;
                st.fit_mode
            };
            set_status(if now { "View: Fit to Window" } else { "View: Actual Size (1:1)" });
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        CMD_VIEW_1TO1 => {
            {
                app().lock().unwrap().fit_mode = false;
            }
            set_status("View: Actual Size (1:1)");
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        CMD_FULLSCREEN => toggle_fullscreen(hwnd),
        CMD_VIEW_LOG => {
            let log_txt = {
                let st = app().lock().unwrap();
                if st.qemu_log.is_empty() {
                    "(No QEMU log messages)".to_string()
                } else {
                    st.qemu_log.join("\r\n")
                }
            };
            MessageBoxW(hwnd, wide(&log_txt).as_ptr(), wide("QEMU Internal Log").as_ptr(), MB_OK | MB_ICONINFORMATION);
        }
        CMD_MIC_CHECK => {
            let base = app().lock().unwrap().base_dir.clone();
            let ps1 = {
                let rt = base.join("runtime").join("Test-Mic.ps1");
                if rt.exists() { rt } else { base.join("Test-Mic.ps1") }
            };
            if ps1.exists() {
                let _ = Command::new("powershell.exe")
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &ps1.to_string_lossy()])
                    .spawn();
            } else {
                MessageBoxW(hwnd, wide("Test-Mic.ps1 not found.").as_ptr(), wide("Mic Check").as_ptr(), MB_OK | MB_ICONINFORMATION);
            }
        }
        CMD_ABOUT => {
            let info = concat!(
                "Win10 Stealth Workstation Shell v1.0 (Rust Native)\r\n\r\n",
                "Hardware Profile: Acer Aspire A315-56 (1C/8T Celeron 5205U, 8GB DDR4, 256GB SSD)\r\n",
                "Stealth Score: VMAware 1/84 (20%, Bare Metal) on both x64 & x86\r\n",
                "UEFI Secure Boot: ON | VBS: Enabled\r\n\r\n",
                "Shortcuts & Features:\r\n",
                "  - Drag & drop files anywhere on the VM screen -> copies to VM Desktop\r\n",
                "  - Bidirectional Host <-> Guest text clipboard (0 extra PCI devices)\r\n",
                "  - Ctrl+Alt+Enter or F11: Toggle Fullscreen\r\n",
                "  - Snapshots: +Snap / Revert / Snaps on toolbar\r\n"
            );
            MessageBoxW(hwnd, wide(info).as_ptr(), wide("About Win10 Stealth VM").as_ptr(), MB_OK | MB_ICONINFORMATION);
        }
        CMD_EXIT => {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        _ => {}
    }
}

unsafe fn paint_window(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    GetClientRect(hwnd, &mut client);
    let cw = (client.right - client.left).max(1);
    let ch = (client.bottom - client.top).max(1);

    // Double buffer onto offscreen bitmap for zero flicker
    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, cw, ch);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    // Extract snapshot of UI state + framebuffer info
    let (
        fullscreen,
        vm_running,
        vm_paused,
        clip_enabled,
        obs_on,
        fit_mode,
        hover_btn,
        bridge_ok,
        status_msg,
        font_ui,
        font_small,
        fb_arc,
    ) = {
        let st = app().lock().unwrap();
        (
            st.fullscreen,
            st.vm_running,
            st.vm_paused,
            st.clip_enabled,
            st.obs_child.is_some(),
            st.fit_mode,
            st.hover_btn,
            st.bridge_connected,
            st.status_msg.clone(),
            st.font_ui as HFONT,
            st.font_small as HFONT,
            st.vnc.as_ref().map(|v| v.fb.clone()),
        )
    };

    // 1. Dark background (#0D0D10)
    let bg_brush = CreateSolidBrush(rgb(13, 13, 16));
    FillRect(mem_dc, &client, bg_brush);
    DeleteObject(bg_brush);

    // 2. Render VM framebuffer in viewport
    let mut fb_w = 0u32;
    let mut fb_h = 0u32;
    let mut vnc_conn = false;
    let vp;
    if let Some(fb_m) = fb_arc {
        let fb = fb_m.lock().unwrap();
        fb_w = fb.width;
        fb_h = fb.height;
        vnc_conn = fb.connected;
        vp = calc_viewport(client, fullscreen, fb_w, fb_h, fit_mode);
        if fb.connected && fb_w > 0 && fb_h > 0 && fb.bgra.len() >= (fb_w * fb_h * 4) as usize {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as DWORD,
                    biWidth: fb_w as i32,
                    biHeight: -(fb_h as i32), // Top-down DIB!
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [0],
            };
            SetStretchBltMode(mem_dc, COLORONCOLOR);
            StretchDIBits(
                mem_dc,
                vp.left,
                vp.top,
                vp.right - vp.left,
                vp.bottom - vp.top,
                0,
                0,
                fb_w as i32,
                fb_h as i32,
                fb.bgra.as_ptr() as *const _,
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    } else {
        vp = calc_viewport(client, fullscreen, 0, 0, fit_mode);
    }

    // Store viewport rect for mouse mapping
    {
        app().lock().unwrap().viewport_rect = vp;
    }

    // If not yet connected, draw clean centered message
    if !vnc_conn {
        SetBkMode(mem_dc, TRANSPARENT);
        SetTextColor(mem_dc, rgb(180, 185, 195));
        SelectObject(mem_dc, font_ui);
        let msg = if vm_running {
            "Connecting to Windows 10 Stealth VM display..."
        } else {
            "VM Powered Off  —  Click 'Power' on the toolbar to start"
        };
        let mut mrc = vp;
        let mw = wide(msg);
        DrawTextW(mem_dc, mw.as_ptr(), -1, &mut mrc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    // 3. Draw VMware-style Dark Toolbar & Status Bar (when not fullscreen)
    if !fullscreen {
        let tb_rc = RECT { left: 0, top: 0, right: cw, bottom: TOOLBAR_H };
        let tb_bg = CreateSolidBrush(rgb(31, 31, 36));
        FillRect(mem_dc, &tb_rc, tb_bg);
        DeleteObject(tb_bg);

        // Bottom hairline border under toolbar
        let pen_border = CreatePen(0, 1, rgb(52, 52, 60));
        let old_pen = SelectObject(mem_dc, pen_border);
        MoveToEx(mem_dc, 0, TOOLBAR_H - 1, std::ptr::null_mut());
        LineTo(mem_dc, cw, TOOLBAR_H - 1);

        SetBkMode(mem_dc, TRANSPARENT);
        SelectObject(mem_dc, font_ui);

        let btn_rects = calc_button_rects();
        for (idx, (id, rc)) in btn_rects.iter().enumerate() {
            let b = &BUTTONS[idx];
            let dynamic_label: &str = match *id {
                CMD_POWER_TOGGLE => if vm_running { "Shutdown" } else { "Power On" },
                CMD_PAUSE_TOGGLE => if vm_paused { "Resume" } else { "Pause" },
                CMD_CLIP_TOGGLE => if clip_enabled { "Clip: ON" } else { "Clip: OFF" },
                CMD_OBS_TOGGLE => if obs_on { "OBS: ON" } else { "OBS Cam" },
                CMD_VIEW_FIT => if fit_mode { "Fit" } else { "1:1" },
                _ => b.label,
            };

            let fill_col = if hover_btn == *id {
                rgb(62, 62, 74)
            } else {
                match *id {
                    CMD_POWER_TOGGLE if !vm_running => rgb(22, 118, 62),
                    CMD_POWER_TOGGLE if vm_running => rgb(46, 46, 54),
                    CMD_PAUSE_TOGGLE if vm_paused => rgb(180, 115, 20),
                    CMD_CLIP_TOGGLE if clip_enabled => rgb(24, 92, 148),
                    CMD_OBS_TOGGLE if obs_on => rgb(168, 42, 52),
                    _ => rgb(44, 44, 52),
                }
            };
            let border_col = if hover_btn == *id {
                rgb(110, 150, 210)
            } else {
                rgb(64, 64, 74)
            };

            let br = CreateSolidBrush(fill_col);
            let pn = CreatePen(0, 1, border_col);
            let ob = SelectObject(mem_dc, br);
            let op = SelectObject(mem_dc, pn);
            RoundRect(mem_dc, rc.left, rc.top, rc.right, rc.bottom, 6, 6);
            SelectObject(mem_dc, ob);
            SelectObject(mem_dc, op);
            DeleteObject(br);
            DeleteObject(pn);

            SetTextColor(mem_dc, rgb(236, 238, 244));
            let mut trc = *rc;
            let lw = wide(dynamic_label);
            DrawTextW(mem_dc, lw.as_ptr(), -1, &mut trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

            if b.sep_after {
                let sx = rc.right + 7;
                SelectObject(mem_dc, pen_border);
                MoveToEx(mem_dc, sx, 9, std::ptr::null_mut());
                LineTo(mem_dc, sx, TOOLBAR_H - 9);
            }
        }

        // 4. Bottom Status Bar
        let sb_top = (ch - STATUS_H).max(TOOLBAR_H);
        let sb_rc = RECT { left: 0, top: sb_top, right: cw, bottom: ch };
        let sb_bg = CreateSolidBrush(rgb(24, 24, 28));
        FillRect(mem_dc, &sb_rc, sb_bg);
        DeleteObject(sb_bg);

        SelectObject(mem_dc, pen_border);
        MoveToEx(mem_dc, 0, sb_top, std::ptr::null_mut());
        LineTo(mem_dc, cw, sb_top);
        SelectObject(mem_dc, old_pen);
        DeleteObject(pen_border);

        SelectObject(mem_dc, font_small);
        SetTextColor(mem_dc, rgb(185, 192, 204));

        let state_str = if !vm_running {
            "Stopped"
        } else if vm_paused {
            "Paused"
        } else {
            "Running"
        };
        let res_str = if fb_w > 0 && fb_h > 0 {
            format!("{}x{}", fb_w, fb_h)
        } else {
            "--".into()
        };
        let bridge_str = if bridge_ok { "Bridge: OK" } else { "Bridge: Wait" };
        let left_text = format!(
            "  {} | {} | {} | {}",
            state_str, res_str, bridge_str, status_msg
        );
        let mut lrc = RECT { left: 4, top: sb_top, right: cw - 370, bottom: ch };
        let lw = wide(&left_text);
        DrawTextW(mem_dc, lw.as_ptr(), -1, &mut lrc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | 0x0800);

        SetTextColor(mem_dc, rgb(115, 200, 145));
        let right_text = "Stealth 1/84  |  Drop files here  |  Ctrl+Alt+Enter: Fullscreen  ";
        let mut rrc = RECT { left: cw - 365, top: sb_top, right: cw - 4, bottom: ch };
        let rw = wide(right_text);
        DrawTextW(mem_dc, rw.as_ptr(), -1, &mut rrc, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | 0x0800);
    }

    BitBlt(hdc, 0, 0, cw, ch, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
    EndPaint(hwnd, &ps);
}

fn map_mouse_to_fb(x: i32, y: i32) -> Option<(u16, u16)> {
    let st = app().lock().unwrap();
    let vp = st.viewport_rect;
    let vnc = st.vnc.as_ref()?;
    let fb = vnc.fb.lock().unwrap();
    if !fb.connected || fb.width == 0 || fb.height == 0 {
        return None;
    }
    let vw = (vp.right - vp.left).max(1);
    let vh = (vp.bottom - vp.top).max(1);
    if x < vp.left || x >= vp.right || y < vp.top || y >= vp.bottom {
        return None;
    }
    let fx = (((x - vp.left) as f64) * (fb.width as f64) / (vw as f64))
        .clamp(0.0, (fb.width - 1) as f64) as u16;
    let fy = (((y - vp.top) as f64) * (fb.height as f64) / (vh as f64))
        .clamp(0.0, (fb.height - 1) as f64) as u16;
    Some((fx, fy))
}

fn forward_pointer(x: i32, y: i32, mask: u8) {
    if let Some((fx, fy)) = map_mouse_to_fb(x, y) {
        let st = app().lock().unwrap();
        if let Some(ref vnc) = st.vnc {
            vnc.send_pointer(fx, fy, mask);
        }
    }
}

unsafe fn build_menu() -> HMENU {
    let menubar = CreateMenu();

    let m_file = CreatePopupMenu();
    AppendMenuW(m_file, MF_STRING, CMD_SEND_FILE, wide("Send File(s) to VM Desktop...").as_ptr());
    AppendMenuW(m_file, MF_STRING, CMD_SCREENSHOT, wide("Take Screenshot (to Desktop)").as_ptr());
    AppendMenuW(m_file, MF_STRING, CMD_VIEW_LOG, wide("View QEMU Internal Log").as_ptr());
    AppendMenuW(m_file, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(m_file, MF_STRING, CMD_EXIT, wide("Exit").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_file as usize, wide("&File").as_ptr());

    let m_vm = CreatePopupMenu();
    AppendMenuW(m_vm, MF_STRING, CMD_POWER_TOGGLE, wide("Power On / Shut Down (ACPI)").as_ptr());
    AppendMenuW(m_vm, MF_STRING, CMD_PAUSE_TOGGLE, wide("Pause / Resume").as_ptr());
    AppendMenuW(m_vm, MF_STRING, CMD_RESTART, wide("Restart Guest").as_ptr());
    AppendMenuW(m_vm, MF_STRING, CMD_FORCE_OFF, wide("Force Power Off").as_ptr());
    AppendMenuW(m_vm, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(m_vm, MF_STRING, CMD_CTRL_ALT_DEL, wide("Send Ctrl+Alt+Del").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_vm as usize, wide("&VM").as_ptr());

    let m_snap = CreatePopupMenu();
    AppendMenuW(m_snap, MF_STRING, CMD_SNAP_TAKE, wide("Take Snapshot").as_ptr());
    AppendMenuW(m_snap, MF_STRING, CMD_SNAP_REVERT, wide("Revert to Latest Snapshot").as_ptr());
    AppendMenuW(m_snap, MF_STRING, CMD_SNAP_LIST, wide("List All Snapshots...").as_ptr());
    AppendMenuW(m_snap, MF_STRING, CMD_SNAP_DELETE, wide("Delete Latest Snapshot").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_snap as usize, wide("&Snapshot").as_ptr());

    let m_view = CreatePopupMenu();
    AppendMenuW(m_view, MF_STRING, CMD_VIEW_FIT, wide("Toggle Fit Window / 1:1").as_ptr());
    AppendMenuW(m_view, MF_STRING, CMD_VIEW_1TO1, wide("Actual Size (1920x1080)").as_ptr());
    AppendMenuW(m_view, MF_STRING, CMD_FULLSCREEN, wide("Fullscreen\tCtrl+Alt+Enter").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_view as usize, wide("&View").as_ptr());

    let m_tools = CreatePopupMenu();
    AppendMenuW(m_tools, MF_STRING, CMD_CLIP_TOGGLE, wide("Toggle Shared Clipboard (2-way)").as_ptr());
    AppendMenuW(m_tools, MF_STRING, CMD_OBS_TOGGLE, wide("Toggle OBS Virtual Cam Stream").as_ptr());
    AppendMenuW(m_tools, MF_STRING, CMD_MIC_CHECK, wide("Measure Host Mic Level").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_tools as usize, wide("&Tools").as_ptr());

    let m_help = CreatePopupMenu();
    AppendMenuW(m_help, MF_STRING, CMD_ABOUT, wide("About & Shortcuts").as_ptr());
    AppendMenuW(menubar, MF_POPUP, m_help as usize, wide("&Help").as_ptr());

    menubar
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: UINT, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_window(hwnd);
            0
        }
        WM_VNC_FRAME | WM_STATUS_UPDATE => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_TIMER => {
            // Monitor QEMU child process exit cleanly
            let mut exited = false;
            {
                let mut st = app().lock().unwrap();
                if let Some(ref mut ch) = st.qemu_child {
                    if let Ok(Some(_)) = ch.try_wait() {
                        st.qemu_child = None;
                        st.vm_running = false;
                        st.vm_paused = false;
                        if let Some(v) = st.vnc.take() {
                            v.stop();
                        }
                        st.status_msg = "Windows 10 VM exited cleanly.".into();
                        exited = true;
                    }
                }
            }
            if exited {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_COMMAND => {
            let id = wp & 0xFFFF;
            handle_command(hwnd, id);
            0
        }
        WM_MOUSEMOVE => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let (fullscreen, prev_hover, mask, tracking) = {
                let st = app().lock().unwrap();
                (st.fullscreen, st.hover_btn, st.mouse_mask, st.tracking_mouse)
            };
            if !tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tme);
                app().lock().unwrap().tracking_mouse = true;
            }
            if !fullscreen && y < TOOLBAR_H {
                let mut hit = 0usize;
                for (id, rc) in calc_button_rects() {
                    if x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom {
                        hit = id;
                        break;
                    }
                }
                if hit != prev_hover {
                    app().lock().unwrap().hover_btn = hit;
                    let tb = RECT { left: 0, top: 0, right: 4000, bottom: TOOLBAR_H };
                    InvalidateRect(hwnd, &tb, 0);
                }
                SetCursor(LoadCursorW(std::ptr::null_mut(), if hit != 0 { IDC_HAND } else { IDC_ARROW }));
            } else {
                if prev_hover != 0 {
                    app().lock().unwrap().hover_btn = 0;
                    let tb = RECT { left: 0, top: 0, right: 4000, bottom: TOOLBAR_H };
                    InvalidateRect(hwnd, &tb, 0);
                }
                forward_pointer(x, y, mask);
            }
            0
        }
        WM_MOUSELEAVE => {
            let prev = {
                let mut st = app().lock().unwrap();
                st.tracking_mouse = false;
                let p = st.hover_btn;
                st.hover_btn = 0;
                p
            };
            if prev != 0 {
                let tb = RECT { left: 0, top: 0, right: 4000, bottom: TOOLBAR_H };
                InvalidateRect(hwnd, &tb, 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            SetFocus(hwnd);
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let fullscreen = app().lock().unwrap().fullscreen;
            if !fullscreen && y < TOOLBAR_H {
                for (id, rc) in calc_button_rects() {
                    if x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom {
                        handle_command(hwnd, id);
                        return 0;
                    }
                }
                return 0;
            }
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask |= 1;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_LBUTTONUP => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask &= !1;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_RBUTTONDOWN => {
            SetFocus(hwnd);
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask |= 4;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_RBUTTONUP => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask &= !4;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_MBUTTONDOWN => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask |= 2;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_MBUTTONUP => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let mask = {
                let mut st = app().lock().unwrap();
                st.mouse_mask &= !2;
                st.mouse_mask
            };
            forward_pointer(x, y, mask);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16;
            let mut pt = POINT {
                x: (lp & 0xFFFF) as i16 as i32,
                y: ((lp >> 16) & 0xFFFF) as i16 as i32,
            };
            // Convert screen coords to client approx via GetWindowRect? Easier: use last viewport center or client rect!
            let mut wr = RECT::default();
            GetWindowRect(hwnd, &mut wr);
            pt.x -= wr.left;
            pt.y -= wr.top + 32;
            let base_mask = app().lock().unwrap().mouse_mask;
            let wbit = if delta > 0 { 8u8 } else { 16u8 };
            if let Some((fx, fy)) = map_mouse_to_fb(pt.x, pt.y) {
                let st = app().lock().unwrap();
                if let Some(ref vnc) = st.vnc {
                    vnc.send_pointer(fx, fy, base_mask | wbit);
                    vnc.send_pointer(fx, fy, base_mask);
                }
            }
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp as u32;
            let ctrl = (GetKeyState(0x11) & 0x8000u16 as i16) != 0;
            let alt = (GetKeyState(0x12) & 0x8000u16 as i16) != 0;
            // Ctrl+Alt+Enter or F11 toggles Fullscreen
            if (ctrl && alt && vk == 0x0D) || vk == 0x7A {
                toggle_fullscreen(hwnd);
                return 0;
            }
            let shift = (GetKeyState(0x10) & 0x8000u16 as i16) != 0;
            let caps = (GetKeyState(0x14) & 1) != 0;
            if let Some(ks) = vk_to_keysym(vk, lp, shift, caps) {
                let st = app().lock().unwrap();
                if let Some(ref vnc) = st.vnc {
                    vnc.send_key(true, ks);
                }
            }
            0
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wp as u32;
            let shift = (GetKeyState(0x10) & 0x8000u16 as i16) != 0;
            let caps = (GetKeyState(0x14) & 1) != 0;
            if let Some(ks) = vk_to_keysym(vk, lp, shift, caps) {
                let st = app().lock().unwrap();
                if let Some(ref vnc) = st.vnc {
                    vnc.send_key(false, ks);
                }
            }
            0
        }
        WM_DROPFILES => {
            let hdrop = wp as HDROP;
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                    let s = String::from_utf16_lossy(&buf[..len as usize]);
                    paths.push(PathBuf::from(s));
                }
            }
            DragFinish(hdrop);
            if !paths.is_empty() {
                send_files_to_guest(paths);
            }
            0
        }
        WM_CLIPBOARDUPDATE => {
            let enabled = app().lock().unwrap().clip_enabled;
            if enabled {
                if let Some(txt) = read_clipboard_text(hwnd) {
                    let h = Sha256::digest(txt.as_bytes());
                    let mut st = app().lock().unwrap();
                    if h != st.last_clip_hash {
                        st.last_clip_hash = h;
                        if let Some(ref tx) = st.bridge_tx {
                            let _ = tx.send((MSG_CLIP_TEXT, txt.into_bytes()));
                        }
                    }
                }
            }
            0
        }
        WM_APPLY_HOST_CLIP => {
            let txt_opt = {
                let mut st = app().lock().unwrap();
                st.pending_host_clip.take()
            };
            if let Some(txt) = txt_opt {
                let h = Sha256::digest(txt.as_bytes());
                {
                    app().lock().unwrap().last_clip_hash = h;
                }
                write_clipboard_text(hwnd, &txt);
            }
            0
        }
        WM_CLOSE => {
            let running = app().lock().unwrap().vm_running;
            if running {
                let choice = MessageBoxW(
                    hwnd,
                    wide("Windows 10 VM is currently running.\n\n  Yes = Send clean ACPI Shut Down & wait\n  No = Force Power Off immediately\n  Cancel = Keep running").as_ptr(),
                    wide("Close Win10 Stealth VM").as_ptr(),
                    MB_YESNOCANCEL | MB_ICONQUESTION,
                );
                if choice == IDYES {
                    set_status("Shutting down Windows cleanly before exit...");
                    let _ = with_qmp(|q| q.system_powerdown());
                    // Wait up to 25s in background? Wait cleanly synchronously so disk flushes!
                    for _ in 0..50 {
                        let done = {
                            let mut st = app().lock().unwrap();
                            if let Some(ref mut ch) = st.qemu_child {
                                ch.try_wait().ok().flatten().is_some()
                            } else {
                                true
                            }
                        };
                        if done {
                            break;
                        }
                        thread::sleep(Duration::from_millis(500));
                    }
                    let _ = with_qmp(|q| q.quit());
                } else if choice == IDNO {
                    let _ = with_qmp(|q| q.quit());
                    let mut st = app().lock().unwrap();
                    if let Some(mut ch) = st.qemu_child.take() {
                        let _ = ch.kill();
                        let _ = ch.wait();
                    }
                } else {
                    return 0;
                }
            }
            {
                let mut st = app().lock().unwrap();
                if let Some(mut obs) = st.obs_child.take() {
                    let _ = obs.kill();
                    let _ = obs.wait();
                }
                if let Some(v) = st.vnc.take() {
                    v.stop();
                }
            }
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            RemoveClipboardFormatListener(hwnd);
            KillTimer(hwnd, 1);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    unsafe {
        SetProcessDPIAware();
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = wide("Win10StealthWorkstationShell");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadIconW(std::ptr::null_mut(), IDI_APPLICATION),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: LoadIconW(std::ptr::null_mut(), IDI_APPLICATION),
        };
        RegisterClassExW(&wc);

        let font_ui = CreateFontW(
            -13, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0,
            wide("Segoe UI").as_ptr(),
        );
        let font_small = CreateFontW(
            -12, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0,
            wide("Segoe UI").as_ptr(),
        );

        let menu = build_menu();
        let job_handle = create_kill_on_close_job();

        let _ = APP.set(Mutex::new(AppState {
            hwnd: 0,
            job_handle,
            base_dir: base_dir_from_exe(),
            qemu_child: None,
            obs_child: None,
            vnc: None,
            vnc_port: 0,
            qmp_port: 0,
            vm_running: false,
            vm_paused: false,
            clip_enabled: true,
            fit_mode: true,
            fullscreen: false,
            saved_place: None,
            menu_handle: menu as usize,
            hover_btn: 0,
            mouse_mask: 0,
            tracking_mouse: false,
            bridge_connected: false,
            bridge_tx: None,
            pending_host_clip: None,
            last_clip_hash: [0u8; 32],
            status_msg: "Initializing...".into(),
            qemu_log: Vec::new(),
            font_ui: font_ui as usize,
            font_small: font_small as usize,
            viewport_rect: RECT::default(),
        }));

        let hwnd = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            cls.as_ptr(),
            wide("Windows 10 Pro — Stealth Workstation (Acer Aspire A315-56)").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1360,
            840,
            std::ptr::null_mut(),
            menu,
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            return;
        }

        // Dark mode title bar
        set_dark_titlebar(hwnd);

        {
            app().lock().unwrap().hwnd = hwnd as usize;
        }

        DragAcceptFiles(hwnd, 1);
        AddClipboardFormatListener(hwnd);
        SetTimer(hwnd, 1, 1000, std::ptr::null());

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        // Start loopback Clipboard & Drag-and-Drop bridge server
        thread::spawn(bridge_server_loop);

        // Auto-start the VM immediately!
        if let Err(e) = start_vm() {
            MessageBoxW(hwnd, wide(&e).as_ptr(), wide("Win10 Stealth VM").as_ptr(), MB_OK | MB_ICONERROR);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
