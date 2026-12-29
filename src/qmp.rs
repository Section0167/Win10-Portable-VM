use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

pub struct QmpClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl QmpClient {
    pub fn connect(port: u16) -> Result<Self, String> {
        let addr = format!("127.0.0.1:{}", port);
        let stream = TcpStream::connect_timeout(
            &addr.parse().map_err(|e| format!("{e}"))?,
            Duration::from_millis(600),
        )
        .map_err(|e| format!("connect: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let reader = BufReader::new(stream.try_clone().map_err(|e| format!("clone: {e}"))?);
        let mut client = Self { stream, reader };
        let _greeting = client.read_line()?;
        client.exec_raw(r#"{"execute":"qmp_capabilities"}"#)?;
        Ok(client)
    }

    fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            return Err("EOF".into());
        }
        Ok(line)
    }

    pub fn exec_raw(&mut self, json: &str) -> Result<String, String> {
        self.stream
            .write_all(json.as_bytes())
            .map_err(|e| format!("write: {e}"))?;
        self.stream
            .write_all(b"\n")
            .map_err(|e| format!("write nl: {e}"))?;
        let _ = self.stream.flush();
        loop {
            let line = self.read_line()?;
            if line.contains(r#""return""#) || line.contains(r#""error""#) {
                return Ok(line);
            }
        }
    }

    pub fn system_powerdown(&mut self) -> Result<String, String> {
        self.exec_raw(r#"{"execute":"system_powerdown"}"#)
    }

    pub fn system_reset(&mut self) -> Result<String, String> {
        self.exec_raw(r#"{"execute":"system_reset"}"#)
    }

    pub fn stop(&mut self) -> Result<String, String> {
        self.exec_raw(r#"{"execute":"stop"}"#)
    }

    pub fn cont(&mut self) -> Result<String, String> {
        self.exec_raw(r#"{"execute":"cont"}"#)
    }

    pub fn quit(&mut self) -> Result<String, String> {
        self.exec_raw(r#"{"execute":"quit"}"#)
    }

    pub fn send_ctrl_alt_del(&mut self) -> Result<String, String> {
        self.exec_raw(
            r#"{"execute":"send-key","arguments":{"keys":[{"type":"qcode","data":"ctrl"},{"type":"qcode","data":"alt"},{"type":"qcode","data":"delete"}],"hold-time":60}}"#,
        )
    }

    pub fn screendump(&mut self, filename: &str) -> Result<String, String> {
        let esc = filename.replace('\\', "\\\\").replace('"', "\\\"");
        self.exec_raw(&format!(
            r#"{{"execute":"screendump","arguments":{{"filename":"{}"}}}}"#,
            esc
        ))
    }

    pub fn hmp(&mut self, cmd: &str) -> Result<String, String> {
        let esc = cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let resp = self.exec_raw(&format!(
            r#"{{"execute":"human-monitor-command","arguments":{{"command-line":"{}"}}}}"#,
            esc
        ))?;
        // Extract JSON string value from {"return": "..."}
        if let Some(pos) = resp.find(r#""return":"#) {
            let rest = resp[pos + 9..].trim();
            if let Some(stripped) = rest.strip_prefix('"') {
                let mut out = String::new();
                let mut chars = stripped.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        match chars.next() {
                            Some('n') => out.push('\n'),
                            Some('r') => out.push('\r'),
                            Some('t') => out.push('\t'),
                            Some('"') => out.push('"'),
                            Some('\\') => out.push('\\'),
                            Some(x) => out.push(x),
                            None => break,
                        }
                    } else if c == '"' {
                        break;
                    } else {
                        out.push(c);
                    }
                }
                return Ok(out);
            }
        }
        Ok(resp)
    }
}
