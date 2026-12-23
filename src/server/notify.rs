use std::ffi::{OsStr, OsString};
use std::io;
use std::pin::pin;
use std::time::Duration;

#[cfg(target_os = "linux")]
type Socket = std::os::unix::net::UnixDatagram;
#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
struct Socket;

const SHORTEST_WATCHDOG: Duration = Duration::from_millis(1);
const DELIVERY_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub struct Notifier {
    socket: Option<Socket>,
    watchdog: Option<Duration>,
}

impl Notifier {
    pub fn from_env() -> Self {
        Self::new(
            std::env::var_os("NOTIFY_SOCKET"),
            watchdog_interval(
                std::env::var("WATCHDOG_USEC").ok().as_deref(),
                std::env::var("WATCHDOG_PID").ok().as_deref(),
                std::process::id(),
            ),
        )
    }

    fn new(address: Option<OsString>, watchdog: Option<Duration>) -> Self {
        let socket = address.and_then(|address| match connect(&address) {
            Ok(socket) => Some(socket),
            Err(err) => {
                tracing::warn!(error = %err, "service manager socket unavailable");
                None
            }
        });
        Self { socket, watchdog }
    }

    pub fn ready(&self) {
        self.report("READY=1", deliver);
    }

    pub fn stopping(&self) {
        self.report("STOPPING=1", deliver);
    }

    pub async fn supervise<T>(&self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        let Some(interval) = self.watchdog.filter(|_| self.socket.is_some()) else {
            return work.await;
        };
        let mut ticks = tokio::time::interval(interval);
        loop {
            tokio::select! {
                done = work.as_mut() => return done,
                _ = ticks.tick() => self.report("WATCHDOG=1", send),
            }
        }
    }

    fn report(&self, state: &str, send: fn(&Socket, &str) -> io::Result<()>) {
        if let Some(socket) = &self.socket
            && let Err(err) = send(socket, state)
        {
            tracing::warn!(error = %err, state, "service manager notification failed");
        }
    }
}

fn watchdog_interval(usec: Option<&str>, pid: Option<&str>, own_pid: u32) -> Option<Duration> {
    if pid.is_some_and(|pid| pid.parse() != Ok(own_pid)) {
        return None;
    }
    let limit = Duration::from_micros(usec?.parse().ok()?);
    (!limit.is_zero()).then(|| (limit / 2).max(SHORTEST_WATCHDOG))
}

#[cfg(target_os = "linux")]
fn connect(address: &OsStr) -> io::Result<Socket> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::SocketAddr;

    let address = match address.as_bytes() {
        [b'@', name @ ..] => SocketAddr::from_abstract_name(name)?,
        [b'/', ..] => SocketAddr::from_pathname(address)?,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let socket = Socket::unbound()?;
    socket.set_nonblocking(true)?;
    socket.set_write_timeout(Some(DELIVERY_LIMIT))?;
    socket.connect_addr(&address)?;
    Ok(socket)
}

#[cfg(target_os = "linux")]
fn send(socket: &Socket, state: &str) -> io::Result<()> {
    socket.send(state.as_bytes()).map(drop)
}

#[cfg(target_os = "linux")]
fn deliver(socket: &Socket, state: &str) -> io::Result<()> {
    socket.set_nonblocking(false)?;
    let sent = send(socket, state);
    socket.set_nonblocking(true)?;
    sent
}

#[cfg(not(target_os = "linux"))]
fn connect(_address: &OsStr) -> io::Result<Socket> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn send(_socket: &Socket, _state: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn deliver(socket: &Socket, state: &str) -> io::Result<()> {
    send(socket, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_runs_at_half_the_limit_of_this_process() {
        let half = Some(Duration::from_secs(15));
        assert_eq!(watchdog_interval(Some("30000000"), None, 7), half);
        assert_eq!(watchdog_interval(Some("30000000"), Some("7"), 7), half);
        assert_eq!(watchdog_interval(Some("30000000"), Some("8"), 7), None);
        assert_eq!(
            watchdog_interval(Some("1"), None, 7),
            Some(SHORTEST_WATCHDOG)
        );
        for usec in [None, Some(""), Some("0"), Some("-5"), Some("x")] {
            assert_eq!(watchdog_interval(usec, None, 7), None, "{usec:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn abstract_sockets_receive_states_and_bad_addresses_are_ignored()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};

        let name = format!("playdqmj1-notify-{}", std::process::id());
        let manager = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
        manager.set_read_timeout(Some(Duration::from_secs(5)))?;
        Notifier::new(Some(format!("@{name}").into()), None).ready();
        let mut state = [0u8; 32];
        let len = manager.recv(&mut state)?;
        assert_eq!(&state[..len], b"READY=1");
        for address in ["", "relative", "/nonexistent/notify"] {
            assert!(Notifier::new(Some(address.into()), None).socket.is_none());
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn never_waits(socket: &Socket) -> Result<bool, Box<dyn std::error::Error>> {
        use std::os::fd::AsRawFd;

        const O_NONBLOCK: u32 = 0o4000;
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", socket.as_raw_fd()))?;
        let flags = info.lines().find_map(|line| line.strip_prefix("flags:"));
        let flags = u32::from_str_radix(flags.ok_or("flags")?.trim(), 8)?;
        Ok(flags & O_NONBLOCK != 0)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_queue_delays_the_stop_state_and_never_loses_it()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};

        let name = format!("playdqmj1-notify-full-{}", std::process::id());
        let manager = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
        manager.set_read_timeout(Some(Duration::from_secs(5)))?;
        let notifier = Notifier::new(Some(format!("@{name}").into()), None);
        let socket = notifier.socket.as_ref().ok_or("socket")?;
        while send(socket, "WATCHDOG=1").is_ok() {}
        let reader = std::thread::spawn(move || -> io::Result<()> {
            std::thread::sleep(DELIVERY_LIMIT / 10);
            let mut state = [0u8; 32];
            loop {
                let len = manager.recv(&mut state)?;
                if &state[..len] == b"STOPPING=1" {
                    return manager.shutdown(std::net::Shutdown::Both);
                }
            }
        });
        notifier.stopping();
        reader.join().map_err(|_| "reader")??;
        assert!(never_waits(socket)?);
        Ok(())
    }
}
