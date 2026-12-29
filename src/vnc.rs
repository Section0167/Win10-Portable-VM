use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub generation: u64,
    pub connected: bool,
}

impl Framebuffer {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            bgra: Vec::new(),
            generation: 0,
            connected: false,
        }
    }
}

pub enum VncInput {
    Pointer { x: u16, y: u16, mask: u8 },
    Key { down: bool, keysym: u32 },
    RequestFull,
    Stop,
}

pub struct VncClient {
    pub fb: Arc<Mutex<Framebuffer>>,
    tx: std::sync::mpsc::Sender<VncInput>,
}

impl VncClient {
    pub fn spawn(
        port: u16,
        notify: Box<dyn Fn() + Send + 'static>,
    ) -> Self {
        let fb = Arc::new(Mutex::new(Framebuffer::new()));
        let fb_bg = fb.clone();
        let (tx, rx) = std::sync::mpsc::channel::<VncInput>();

        thread::spawn(move || {
            let addr = format!("127.0.0.1:{}", port);
            let mut stopped = false;

            while !stopped {
                // Drain stop signal if queued
                while let Ok(ev) = rx.try_recv() {
                    if matches!(ev, VncInput::Stop) {
                        stopped = true;
                        break;
                    }
                }
                if stopped {
                    break;
                }

                let stream = match TcpStream::connect_timeout(
                    &addr.parse().unwrap(),
                    Duration::from_millis(500),
                ) {
                    Ok(s) => s,
                    Err(_) => {
                        thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

                if let Err(_) = run_session(stream, &fb_bg, &rx, &*notify, &mut stopped) {
                    if let Ok(mut f) = fb_bg.lock() {
                        f.connected = false;
                    }
                    notify();
                    if !stopped {
                        thread::sleep(Duration::from_millis(300));
                    }
                }
            }
        });

        Self { fb, tx }
    }

    pub fn send_pointer(&self, x: u16, y: u16, mask: u8) {
        let _ = self.tx.send(VncInput::Pointer { x, y, mask });
    }

    pub fn send_key(&self, down: bool, keysym: u32) {
        let _ = self.tx.send(VncInput::Key { down, keysym });
    }

    pub fn request_full(&self) {
        let _ = self.tx.send(VncInput::RequestFull);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(VncInput::Stop);
    }
}

fn run_session(
    mut stream: TcpStream,
    fb: &Arc<Mutex<Framebuffer>>,
    rx: &std::sync::mpsc::Receiver<VncInput>,
    notify: &(dyn Fn() + Send),
    stopped: &mut bool,
) -> std::io::Result<()> {
    // 1. RFB handshake
    let mut ver = [0u8; 12];
    stream.read_exact(&mut ver)?;
    stream.write_all(b"RFB 003.008\n")?;

    // Security types
    let mut nsec = [0u8; 1];
    stream.read_exact(&mut nsec)?;
    if nsec[0] == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::Other, "no sec types"));
    }
    let mut types = vec![0u8; nsec[0] as usize];
    stream.read_exact(&mut types)?;
    // Choose None (1)
    stream.write_all(&[1u8])?;
    let mut sec_res = [0u8; 4];
    stream.read_exact(&mut sec_res)?;
    if u32::from_be_bytes(sec_res) != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "auth failed"));
    }

    // ClientInit (shared = 1)
    stream.write_all(&[1u8])?;

    // ServerInit
    let mut sinit = [0u8; 24];
    stream.read_exact(&mut sinit)?;
    let mut width = u16::from_be_bytes([sinit[0], sinit[1]]) as u32;
    let mut height = u16::from_be_bytes([sinit[2], sinit[3]]) as u32;
    let name_len = u32::from_be_bytes([sinit[20], sinit[21], sinit[22], sinit[23]]) as usize;
    let mut name_buf = vec![0u8; name_len.min(4096)];
    if name_len > 0 {
        stream.read_exact(&mut name_buf)?;
    }

    // SetPixelFormat: 32bpp little-endian BGRA (matches Win32 BI_RGB DIB directly!)
    let pf: [u8; 20] = [
        0, 0, 0, 0, // msg=0 + 3 pad
        32,         // bits-per-pixel
        24,         // depth
        0,          // big-endian-flag = 0 (little-endian)
        1,          // true-colour-flag = 1
        0, 255,     // red-max = 255
        0, 255,     // green-max = 255
        0, 255,     // blue-max = 255
        16,         // red-shift = 16
        8,          // green-shift = 8
        0,          // blue-shift = 0
        0, 0, 0,    // pad
    ];
    stream.write_all(&pf)?;

    // SetEncodings: Raw (0), CopyRect (1), DesktopSize (-223)
    let mut enc = [0u8; 4 + 12];
    enc[0] = 2;
    enc[2..4].copy_from_slice(&3u16.to_be_bytes());
    enc[4..8].copy_from_slice(&0i32.to_be_bytes());
    enc[8..12].copy_from_slice(&1i32.to_be_bytes());
    enc[12..16].copy_from_slice(&(-223i32).to_be_bytes());
    stream.write_all(&enc)?;

    {
        let mut f = fb.lock().unwrap();
        f.width = width;
        f.height = height;
        f.bgra = vec![0u8; (width * height * 4) as usize];
        f.connected = true;
        f.generation += 1;
    }
    notify();

    // Writer clone for input events (runs independently so input never blocks on frame reads!)
    let mut wstream = stream.try_clone()?;
    let w_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let w_stop_flag = w_stop.clone();

    // Send initial non-incremental framebuffer request
    send_fb_req(&mut wstream, false, width as u16, height as u16)?;

    // Use a separate thread? Actually we can multiplex via a short read timeout (16ms) OR spawn writer.
    // Wait: rx isn't Sync, so let's poll rx between frames and use 12ms read timeout on stream!
    let _ = stream.set_read_timeout(Some(Duration::from_millis(12)));

    let mut req_pending = true;
    let mut last_req = std::time::Instant::now();
    let mut scratch: Vec<u8> = Vec::with_capacity(1920 * 1080 * 4);

    loop {
        // 1. Flush all pending input events immediately
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VncInput::Pointer { x, y, mask } => {
                    let mut msg = [0u8; 6];
                    msg[0] = 5;
                    msg[1] = mask;
                    msg[2..4].copy_from_slice(&x.to_be_bytes());
                    msg[4..6].copy_from_slice(&y.to_be_bytes());
                    wstream.write_all(&msg)?;
                }
                VncInput::Key { down, keysym } => {
                    let mut msg = [0u8; 8];
                    msg[0] = 4;
                    msg[1] = if down { 1 } else { 0 };
                    msg[4..8].copy_from_slice(&keysym.to_be_bytes());
                    wstream.write_all(&msg)?;
                }
                VncInput::RequestFull => {
                    send_fb_req(&mut wstream, false, width as u16, height as u16)?;
                    req_pending = true;
                    last_req = std::time::Instant::now();
                }
                VncInput::Stop => {
                    *stopped = true;
                    w_stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Ok(());
                }
            }
        }

        // Keep requesting incremental updates smoothly (~60 Hz max)
        if !req_pending && last_req.elapsed() >= Duration::from_millis(14) {
            send_fb_req(&mut wstream, true, width as u16, height as u16)?;
            req_pending = true;
            last_req = std::time::Instant::now();
        } else if req_pending && last_req.elapsed() >= Duration::from_millis(500) {
            send_fb_req(&mut wstream, true, width as u16, height as u16)?;
            last_req = std::time::Instant::now();
        }

        // 2. Try reading next server message (12ms timeout)
        let mut msg_type = [0u8; 1];
        match stream.read_exact(&mut msg_type) {
            Ok(()) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }

        // Switch to longer timeout while reading rest of message payload
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));

        match msg_type[0] {
            0 => {
                // FramebufferUpdate
                let mut hdr = [0u8; 3];
                stream.read_exact(&mut hdr)?;
                let nrects = u16::from_be_bytes([hdr[1], hdr[2]]);
                let mut changed = false;

                for _ in 0..nrects {
                    let mut rh = [0u8; 12];
                    stream.read_exact(&mut rh)?;
                    let rx_pos = u16::from_be_bytes([rh[0], rh[1]]) as u32;
                    let ry_pos = u16::from_be_bytes([rh[2], rh[3]]) as u32;
                    let rw = u16::from_be_bytes([rh[4], rh[5]]) as u32;
                    let rh_px = u16::from_be_bytes([rh[6], rh[7]]) as u32;
                    let encoding = i32::from_be_bytes([rh[8], rh[9], rh[10], rh[11]]);

                    if encoding == -223 {
                        // DesktopSize pseudo-encoding
                        width = rw;
                        height = rh_px;
                        let mut f = fb.lock().unwrap();
                        f.width = width;
                        f.height = height;
                        f.bgra = vec![0u8; (width * height * 4) as usize];
                        f.generation += 1;
                        changed = true;
                        send_fb_req(&mut wstream, false, width as u16, height as u16)?;
                    } else if encoding == 0 {
                        // Raw BGRA
                        let bytes = (rw as usize) * (rh_px as usize) * 4;
                        if scratch.len() < bytes {
                            scratch.resize(bytes, 0);
                        }
                        stream.read_exact(&mut scratch[..bytes])?;
                        let mut f = fb.lock().unwrap();
                        if f.width == width && f.height == height {
                            let stride = (width as usize) * 4;
                            let row_bytes = (rw as usize) * 4;
                            if rx_pos == 0 && rw == width && ry_pos + rh_px <= height {
                                let dst_off = (ry_pos as usize) * stride;
                                f.bgra[dst_off..dst_off + bytes].copy_from_slice(&scratch[..bytes]);
                            } else {
                                for y in 0..rh_px {
                                    let dy = ry_pos + y;
                                    if dy >= height {
                                        break;
                                    }
                                    let src_off = (y as usize) * row_bytes;
                                    let dst_off = (dy as usize) * stride + (rx_pos as usize) * 4;
                                    let avail = stride.saturating_sub((rx_pos as usize) * 4);
                                    let copy_len = row_bytes.min(avail);
                                    f.bgra[dst_off..dst_off + copy_len]
                                        .copy_from_slice(&scratch[src_off..src_off + copy_len]);
                                }
                            }
                            f.generation += 1;
                            changed = true;
                        }
                    } else if encoding == 1 {
                        // CopyRect
                        let mut cp = [0u8; 4];
                        stream.read_exact(&mut cp)?;
                        let sx = u16::from_be_bytes([cp[0], cp[1]]) as u32;
                        let sy = u16::from_be_bytes([cp[2], cp[3]]) as u32;
                        let mut f = fb.lock().unwrap();
                        if f.width == width && f.height == height {
                            let stride = (width as usize) * 4;
                            let row_bytes = (rw as usize) * 4;
                            let total = (rh_px as usize) * row_bytes;
                            if scratch.len() < total {
                                scratch.resize(total, 0);
                            }
                            for y in 0..rh_px {
                                if sy + y >= height {
                                    break;
                                }
                                let src = ((sy + y) as usize) * stride + (sx as usize) * 4;
                                let dst = (y as usize) * row_bytes;
                                let copy_len = row_bytes.min(stride.saturating_sub((sx as usize) * 4));
                                scratch[dst..dst + copy_len].copy_from_slice(&f.bgra[src..src + copy_len]);
                            }
                            for y in 0..rh_px {
                                if ry_pos + y >= height {
                                    break;
                                }
                                let src = (y as usize) * row_bytes;
                                let dst = ((ry_pos + y) as usize) * stride + (rx_pos as usize) * 4;
                                let copy_len = row_bytes.min(stride.saturating_sub((rx_pos as usize) * 4));
                                f.bgra[dst..dst + copy_len].copy_from_slice(&scratch[src..src + copy_len]);
                            }
                            f.generation += 1;
                            changed = true;
                        }
                    } else {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("unsupported encoding {}", encoding),
                        ));
                    }
                }
                req_pending = false;
                if changed {
                    notify();
                }
            }
            1 => {
                // SetColourMapEntries (skip)
                let mut hdr = [0u8; 5];
                stream.read_exact(&mut hdr)?;
                let cnt = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
                let mut skip = vec![0u8; cnt * 6];
                stream.read_exact(&mut skip)?;
            }
            2 => {} // Bell
            3 => {
                // ServerCutText (skip; we use our dedicated UTF-8 bridge!)
                let mut hdr = [0u8; 7];
                stream.read_exact(&mut hdr)?;
                let len = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]) as usize;
                let mut skip = vec![0u8; len.min(4 * 1024 * 1024)];
                if len > 0 {
                    stream.read_exact(&mut skip)?;
                }
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unknown rfb msg",
                ));
            }
        }

        let _ = stream.set_read_timeout(Some(Duration::from_millis(12)));
    }
}

fn send_fb_req(stream: &mut TcpStream, incremental: bool, w: u16, h: u16) -> std::io::Result<()> {
    let mut req = [0u8; 10];
    req[0] = 3;
    req[1] = if incremental { 1 } else { 0 };
    req[6..8].copy_from_slice(&w.to_be_bytes());
    req[8..10].copy_from_slice(&h.to_be_bytes());
    stream.write_all(&req)
}

/// Convert Win32 Virtual-Key + lParam/Shift state into X11 KeySym for RFB KeyEvent.
pub fn vk_to_keysym(vk: u32, lparam: isize, shift_down: bool, caps_on: bool) -> Option<u32> {
    let extended = ((lparam >> 24) & 1) != 0;
    match vk {
        0x08 => Some(0xFF08), // BackSpace
        0x09 => Some(0xFF09), // Tab
        0x0D => Some(if extended { 0xFF8D } else { 0xFF0D }), // Return / KP_Enter
        0x10 => Some(0xFFE1), // Shift_L
        0x11 => Some(if extended { 0xFFE4 } else { 0xFFE3 }), // Control_R / L
        0x12 => Some(if extended { 0xFFEA } else { 0xFFE9 }), // Alt_R / L
        0x13 => Some(0xFF13), // Pause
        0x14 => Some(0xFFE5), // Caps_Lock
        0x1B => Some(0xFF1B), // Escape
        0x20 => Some(0x0020), // Space
        0x21 => Some(0xFF55), // Page_Up
        0x22 => Some(0xFF56), // Page_Down
        0x23 => Some(0xFF57), // End
        0x24 => Some(0xFF50), // Home
        0x25 => Some(0xFF51), // Left
        0x26 => Some(0xFF52), // Up
        0x27 => Some(0xFF53), // Right
        0x28 => Some(0xFF54), // Down
        0x2C => Some(0xFF61), // PrintScreen
        0x2D => Some(0xFF63), // Insert
        0x2E => Some(0xFFFF), // Delete
        0x5B => Some(0xFFEB), // Super_L (Left Win)
        0x5C => Some(0xFFEC), // Super_R (Right Win)
        0x5D => Some(0xFF67), // Menu
        0x70..=0x7B => Some(0xFFBE + (vk - 0x70)), // F1..F12
        0x90 => Some(0xFF7F), // Num_Lock
        0x91 => Some(0xFF14), // Scroll_Lock
        0xA0 => Some(0xFFE1), // LShift
        0xA1 => Some(0xFFE2), // RShift
        0xA2 => Some(0xFFE3), // LCtrl
        0xA3 => Some(0xFFE4), // RCtrl
        0xA4 => Some(0xFFE9), // LAlt
        0xA5 => Some(0xFFEA), // RAlt
        0x60..=0x69 => Some(0xFFB0 + (vk - 0x60)), // Numpad 0..9
        0x6A => Some(0xFFAA), // KP_Multiply
        0x6B => Some(0xFFAB), // KP_Add
        0x6D => Some(0xFFAD), // KP_Subtract
        0x6E => Some(0xFFAE), // KP_Decimal
        0x6F => Some(0xFFAF), // KP_Divide
        0x30..=0x39 => {
            if shift_down {
                let syms = [b')', b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'('];
                Some(syms[(vk - 0x30) as usize] as u32)
            } else {
                Some(vk)
            }
        }
        0x41..=0x5A => {
            let upper = shift_down ^ caps_on;
            Some(if upper { vk } else { vk + 32 })
        }
        0xBA => Some(if shift_down { b':' as u32 } else { b';' as u32 }),
        0xBB => Some(if shift_down { b'+' as u32 } else { b'=' as u32 }),
        0xBC => Some(if shift_down { b'<' as u32 } else { b',' as u32 }),
        0xBD => Some(if shift_down { b'_' as u32 } else { b'-' as u32 }),
        0xBE => Some(if shift_down { b'>' as u32 } else { b'.' as u32 }),
        0xBF => Some(if shift_down { b'?' as u32 } else { b'/' as u32 }),
        0xC0 => Some(if shift_down { b'~' as u32 } else { b'`' as u32 }),
        0xDB => Some(if shift_down { b'{' as u32 } else { b'[' as u32 }),
        0xDC => Some(if shift_down { b'|' as u32 } else { b'\\' as u32 }),
        0xDD => Some(if shift_down { b'}' as u32 } else { b']' as u32 }),
        0xDE => Some(if shift_down { b'"' as u32 } else { b'\'' as u32 }),
        _ => None,
    }
}
