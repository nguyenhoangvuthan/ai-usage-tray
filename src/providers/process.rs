//! Bounded process I/O. Each CLI gets its own process group and is reaped on Drop.
use anyhow::{Result, bail, ensure};
use std::{
    io::{Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub struct Process {
    child: Child,
    buffer: Vec<u8>,
}
impl Process {
    pub fn spawn(command: &mut Command) -> Result<Self> {
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        Ok(Self {
            child,
            buffer: Vec::new(),
        })
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
    pub fn send(&mut self, value: &serde_json::Value) -> Result<()> {
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("CLI stdin closed"))?;
        serde_json::to_writer(&mut *stdin, value)?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;
        Ok(())
    }
    fn read_chunk(&mut self, deadline: Instant) -> Result<usize> {
        let out = self
            .child
            .stdout
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("CLI stdout closed"))?;
        loop {
            ensure!(Instant::now() < deadline, "CLI timeout");
            let mut fd = libc::pollfd {
                fd: out.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let millis = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .max(1)
                .min(i32::MAX as u128) as i32;
            // SAFETY: fd points to one initialized pollfd for the duration of poll.
            let ready = unsafe { libc::poll(&mut fd, 1, millis) };
            if ready < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.into());
            }
            ensure!(ready != 0, "CLI timeout");
            let mut bytes = [0u8; 65536];
            let n = out.read(&mut bytes)?;
            ensure!(
                self.buffer.len() + n <= MAX_RESPONSE,
                "Phản hồi CLI quá lớn"
            );
            self.buffer.extend_from_slice(&bytes[..n]);
            return Ok(n);
        }
    }
    pub fn line(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        loop {
            ensure!(Instant::now() < deadline, "CLI timeout");
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                return Ok(self.buffer.drain(..=end).collect());
            }
            if self.read_chunk(deadline)? == 0 {
                bail!("CLI đã đóng kết nối");
            }
        }
    }
    pub fn output(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.child.stdin.take();
        let deadline = Instant::now() + timeout;
        while self.read_chunk(deadline)? != 0 {}
        loop {
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "CLI trả lỗi");
                return Ok(std::mem::take(&mut self.buffer));
            }
            ensure!(Instant::now() < deadline, "CLI timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if self.running() {
            // SAFETY: the child was spawned in a fresh process group with pgid == pid.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            while self.running() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if self.running() {
                unsafe {
                    libc::kill(-(self.child.id() as i32), libc::SIGKILL);
                }
            }
        }
        let _ = self.child.wait();
    }
}
