//! A way in from an engine's VM to KALYPSO's loopback ports (#196).
//!
//! The gateway and the egress proxy listen on 127.0.0.1. Docker Desktop and Podman machines with
//! user-mode networking forward a relay's `host-gateway` connections there. Podman's WSL machine
//! without it (the default on Windows) doesn't: `host-gateway` is the Windows end of the WSL
//! network, an address of this computer that nothing listens on. So KALYPSO listens on exactly
//! that address too, and pipes it to loopback. Callers still need a sandbox's key.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;

use tokio::net::{TcpListener, TcpStream};

static OPEN: Mutex<Option<HashSet<SocketAddr>>> = Mutex::new(None);

/// The address other machines on the local network see. Connecting a UDP socket sends nothing;
/// it only asks the system which of its addresses it would use.
fn lan_address() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

/// Whether `ip` is this computer's end of the WSL network: the only adapter worth listening on.
/// Windows calls it "vEthernet (WSL)" or "vEthernet (WSL (Hyper-V firewall))".
#[cfg(windows)]
pub async fn on_wsl_adapter(ip: IpAddr) -> bool {
    let ask = format!("(Get-NetIPAddress -IPAddress '{ip}' -ErrorAction SilentlyContinue).InterfaceAlias");
    let mut cmd = tokio::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ask]).stdin(std::process::Stdio::null()).kill_on_drop(true);
    cmd.creation_flags(0x0800_0000); // no console window
    match tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout).trim().starts_with("vEthernet (WSL"),
        _ => false,
    }
}

/// Only Windows needs a way in.
#[cfg(not(windows))]
pub async fn on_wsl_adapter(_: IpAddr) -> bool {
    false
}

/// Listen on `ip:port` and pipe each connection to `127.0.0.1:port`. Does nothing when that is
/// already open. Fails when `ip` isn't an address of this computer (the engine forwards it
/// itself then), and refuses public addresses and the one the local network sees.
pub async fn open(ip: IpAddr, port: u16) -> std::io::Result<()> {
    let private = ip.is_loopback() || matches!(ip, IpAddr::V4(v4) if v4.is_private());
    if !private || Some(ip) == lan_address() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("other computers may reach {ip}, so KALYPSO won't listen there"),
        ));
    }
    let addr = SocketAddr::new(ip, port);
    if OPEN.lock().unwrap().as_ref().is_some_and(|o| o.contains(&addr)) {
        return Ok(());
    }
    let listener = TcpListener::bind(addr).await?;
    OPEN.lock().unwrap().get_or_insert_with(HashSet::new).insert(addr);
    tracing::info!(%addr, "listening for sandboxes on the engine's network");
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((mut from, _)) => {
                    tokio::spawn(async move {
                        if let Ok(mut to) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
                            let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                        }
                    });
                }
                // The address went away with the engine's network: let a later call open it again.
                Err(e) => {
                    tracing::warn!(%addr, error = %e, "stopped listening on the engine's network");
                    if let Some(o) = OPEN.lock().unwrap().as_mut() {
                        o.remove(&addr);
                    }
                    return;
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn pipes_another_local_address_to_loopback() {
        let up = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = up.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = up.accept().await.unwrap();
            let mut b = [0u8; 4];
            s.read_exact(&mut b).await.unwrap();
            s.write_all(&b).await.unwrap();
        });
        let ip: IpAddr = "::1".parse().unwrap();
        open(ip, port).await.unwrap();
        open(ip, port).await.unwrap(); // already open
        let mut c = TcpStream::connect((ip, port)).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut b = [0u8; 4];
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
    }

    #[tokio::test]
    async fn refuses_addresses_others_can_reach_or_that_are_not_ours() {
        assert!(open("0.0.0.0".parse().unwrap(), 1).await.is_err());
        if let Some(lan) = lan_address().filter(|a| !a.is_loopback()) {
            assert_eq!(open(lan, 0).await.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        }
        for public in ["8.8.8.8", "2001:db8::1", "::"] {
            assert_eq!(open(public.parse().unwrap(), 0).await.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied, "{public}");
        }
        assert_eq!(open("10.255.255.1".parse().unwrap(), 0).await.unwrap_err().kind(), std::io::ErrorKind::AddrNotAvailable);
    }
}
