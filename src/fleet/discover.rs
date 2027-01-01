//! Computers on the local network, for adding machines: whatever advertises
//! ssh over Bonjour (Macs with Remote Login on, Linux with Avahi), Macs that
//! don't (yet) — Remote Login is off there — and what announces nothing over
//! Bonjour and is asked directly: Windows PCs, most Linux servers, switches,
//! routers and firewalls.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::Serialize;
use tokio::sync::Semaphore;

/// The PowerShell that turns on a Windows PC's OpenSSH Server, now and at
/// every start (installing it leaves the service off), and lets it in from
/// this network and the tailnet whatever Windows calls them: its firewall
/// rule is for Private networks only, and Windows files a new Wi-Fi, and
/// Tailscale, under Public. The same addresses as the agent's own rule.
pub const OPENSSH_ON: &str = "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Set-Service sshd -StartupType Automatic; Start-Service sshd; Set-NetFirewallRule -Name OpenSSH-Server-In-TCP -Profile Any -RemoteAddress 'LocalSubnet', '100.64.0.0/10', 'fd7a:115c:a1e0::/48'";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkHost {
    /// What it calls itself ("Mac-Webtech-025", "beelink", "EVO-T2S").
    pub name: String,
    /// What to add it by: its Bonjour name ("Mac-Webtech-025.local"), or a
    /// Windows PC's address when no name of it leads there.
    pub host: String,
    /// Its addresses on this network.
    pub addresses: Vec<String>,
    /// Answers ssh: it can be added as it is. Network equipment (see `kind`)
    /// rarely has the shell Muxin needs.
    pub ssh: bool,
    /// A Mac (Remote Login is how its ssh is turned on).
    pub mac: bool,
    /// A Windows PC (OpenSSH Server is how its ssh is turned on).
    pub windows: bool,
    /// What else it looks like, when something shows: a guess.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// Who makes it, for network equipment ("Cisco", "Fortinet").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Linux,
    /// A switch, router or access point: from outside, they answer alike.
    Network,
    Firewall,
}

impl NetworkHost {
    /// A switch, router, access point or firewall, as people say it ("Cisco
    /// network device"). Most have a command line of their own and no shell for
    /// Muxin to use. It's a guess, so it never keeps one from being added.
    pub fn equipment(&self) -> Option<String> {
        let what = match self.kind? {
            Kind::Linux => return None,
            Kind::Network => "network device",
            Kind::Firewall => "firewall",
        };
        Some(self.make.map_or_else(|| what.to_string(), |make| format!("{make} {what}")))
    }
}

/// What an ssh greeting gives away. Many say nothing of the system (Fedora's,
/// a Mac's, most firewalls'): None. Nor does Dropbear's: access points have
/// it, and so do small Linux computers.
fn from_greeting(greeting: &str) -> Option<(Kind, Option<&'static str>)> {
    let g = greeting.to_ascii_lowercase();
    let known = [
        ("cisco", Kind::Network, Some("Cisco")),
        ("rosssh", Kind::Network, Some("MikroTik")),
        ("huawei", Kind::Network, Some("Huawei")),
        ("comware", Kind::Network, Some("H3C")),
        // What HP's ProCurve and Aruba switches run.
        ("mocana", Kind::Network, Some("HPE")),
        ("netscreen", Kind::Firewall, Some("Juniper")),
        ("ubuntu", Kind::Linux, None),
        ("debian", Kind::Linux, None),
        ("raspbian", Kind::Linux, None),
    ];
    known.into_iter().find(|(word, ..)| g.contains(word)).map(|(_, kind, make)| (kind, make))
}

/// What the certificate of a device's own web page gives away: firewalls make
/// one for themselves, with their maker's name in it. Only whom it's for
/// counts: a server's can come from a firewall's certificate authority.
fn from_certificate(der: &[u8]) -> Option<(Kind, Option<&'static str>)> {
    let known: [(&[u8], Kind, &str); 10] = [
        (b"Fortinet", Kind::Firewall, "Fortinet"),
        (b"Palo Alto Networks", Kind::Firewall, "Palo Alto"),
        (b"pfSense", Kind::Firewall, "pfSense"),
        (b"OPNsense", Kind::Firewall, "OPNsense"),
        (b"SonicWALL", Kind::Firewall, "SonicWall"),
        (b"WatchGuard", Kind::Firewall, "WatchGuard"),
        (b"Stormshield", Kind::Firewall, "Stormshield"),
        (b"Sophos", Kind::Firewall, "Sophos"),
        // Every UniFi console's, gateway or not.
        (b"unifi.local", Kind::Network, "UniFi"),
        (b"IOS-Self-Signed-Certificate", Kind::Network, "Cisco"),
    ];
    let subject = subject(der)?;
    known.into_iter().find(|(word, ..)| subject.windows(word.len()).any(|w| w == *word)).map(|(_, kind, make)| (kind, Some(make)))
}

/// The subject of a certificate, still encoded.
fn subject(der: &[u8]) -> Option<&[u8]> {
    /// The first DER element: its tag, its content, and what follows it.
    fn element(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = der.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (len, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            let (bytes, rest) = rest.split_at_checked(usize::from(first & 0x7f)).filter(|(b, _)| (1..=4).contains(&b.len()))?;
            (bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b)), rest)
        };
        let (content, rest) = rest.split_at_checked(len)?;
        Some((tag, content, rest))
    }
    let (_, certificate, _) = element(der)?;
    let (_, mut at, _) = element(certificate)?;
    // The version is left out of the oldest ones.
    if at.first() == Some(&0xa0) {
        at = element(at)?.2;
    }
    // Serial number, signature algorithm, issuer, validity.
    for _ in 0..4 {
        at = element(at)?.2;
    }
    element(at).map(|(_, subject, _)| subject)
}

/// Apple devices that aren't computers. HomePods and Apple TVs say their
/// model; iPads and iPhones don't (nor do Macs), and tell by their flags: a
/// Mac's have 0x20000, an iPad's 0x10000 instead.
fn not_a_computer(model: &str, flags: Option<&str>) -> bool {
    if !model.is_empty() {
        return ["AudioAccessory", "AppleTV", "iPhone", "iPad", "Watch", "RealityDevice", "iPod"].iter().any(|p| model.starts_with(p));
    }
    flags.and_then(|f| u64::from_str_radix(f.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()).is_some_and(|f| f & 0x20000 == 0)
}

/// Listens on the local network for `listen`, then lists what answered.
pub fn browse(listen: Duration) -> Vec<NetworkHost> {
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return Vec::new() };
    let types = ["_ssh._tcp.local.", "_sftp-ssh._tcp.local.", "_companion-link._tcp.local."];
    let receivers: Vec<(&str, _)> = types.iter().filter_map(|t| daemon.browse(t).ok().map(|rx| (*t, rx))).collect();
    // By Bonjour host name, lowercased.
    let mut found: BTreeMap<String, NetworkHost> = BTreeMap::new();
    let deadline = Instant::now() + listen;
    while Instant::now() < deadline {
        for (ty, rx) in &receivers {
            while let Ok(event) = rx.try_recv() {
                let mdns_sd::ServiceEvent::ServiceResolved(s) = event else { continue };
                let host = s.get_hostname().trim_end_matches('.').to_string();
                if host.is_empty() {
                    continue;
                }
                let apple = *ty == "_companion-link._tcp.local.";
                if apple && not_a_computer(s.get_property_val_str("rpMd").unwrap_or(""), s.get_property_val_str("rpFl")) {
                    continue;
                }
                let instance = s.get_fullname().split('.').next().unwrap_or("").to_string();
                let entry = found.entry(host.to_ascii_lowercase()).or_insert_with(|| NetworkHost {
                    name: host.trim_end_matches(".local").to_string(),
                    host: host.clone(),
                    addresses: Vec::new(),
                    ssh: false,
                    mac: false,
                    windows: false,
                    kind: None,
                    make: None,
                });
                // The name people gave it reads better than the host name.
                if apple && !instance.is_empty() {
                    entry.name = instance;
                }
                entry.ssh |= !apple;
                entry.mac |= apple;
                for ip in s.get_addresses_v4() {
                    let ip = ip.to_string();
                    if !entry.addresses.contains(&ip) {
                        entry.addresses.push(ip);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = daemon.shutdown();
    let mut hosts: Vec<NetworkHost> = found.into_values().collect();
    sort(&mut hosts);
    hosts
}

/// Ready to add first (those known to be computers before the others), then
/// what needs its ssh turned on, then network equipment; each by name.
fn sort(hosts: &mut [NetworkHost]) {
    let rank = |h: &NetworkHost| (h.equipment().is_some(), !h.ssh, h.kind.is_none() && !h.mac && !h.windows);
    hosts.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())));
}

/// What Bonjour found, with what it couldn't: a computer it already lists by
/// one of its addresses keeps its name there, and gains what it turned out to
/// be. One that answered ssh has it on, whatever Bonjour says.
pub fn with_asked(mut found: Vec<NetworkHost>, asked: Vec<NetworkHost>) -> Vec<NetworkHost> {
    for host in asked {
        match found.iter_mut().find(|n| n.addresses.iter().any(|a| host.addresses.contains(a))) {
            Some(n) => {
                n.ssh |= host.ssh;
                if !n.mac && n.kind.is_none() {
                    (n.kind, n.make) = (host.kind, host.make);
                }
            }
            None => found.push(host),
        }
    }
    sort(&mut found);
    found
}

const SSH: u16 = 22;
const RDP: u16 = 3389;
const HTTPS: u16 = 443;

/// How long a computer gets to answer on a port: it's on this network.
const ANSWER: Duration = Duration::from_millis(600);

/// What answers on this network without announcing itself over Bonjour: the
/// other addresses of this computer's /24 are asked on two ports. Ssh's,
/// where the greeting often says what it is (Windows, Ubuntu, a Cisco), and
/// Remote Desktop's, for a Windows PC whose OpenSSH is still off. Each is
/// named by its Remote Desktop certificate or the network's name for it, and
/// added by its Bonjour name when that answers (Windows answers for its own),
/// else by its address. Nobody signs in anywhere.
pub async fn ask_around() -> Vec<NetworkHost> {
    let Some(me) = this_address() else { return Vec::new() };
    let spare = Arc::new(Semaphore::new(sockets_to_spare()));
    let mine = my_addresses();
    let [a, b, c, _] = me.octets();
    let around = (1..=254).map(|d| Ipv4Addr::new(a, b, c, d)).filter(|ip| *ip != me && !mine.contains(ip));
    let answered = futures::future::join_all(around.map(|ip| {
        let spare = spare.clone();
        async move {
            let (ssh, rdp) = tokio::join!(ssh_greeting(ip, &spare), answers(ip, RDP, &spare));
            (ip, ssh, rdp)
        }
    }))
    .await;
    let hosts = answered.into_iter().filter_map(|(ip, ssh, rdp)| {
        // Something on ssh's port that doesn't greet like ssh isn't any.
        let greeting = ssh.as_deref().filter(|g| !g.is_empty()).map(str::to_string);
        // Remote Desktop with no ssh at all: a PC whose OpenSSH is off.
        // Beside another ssh, it's a Linux machine's xrdp.
        (greeting.is_some() || (rdp && ssh.is_none())).then_some((ip, greeting, rdp))
    });
    futures::future::join_all(hosts.map(|(ip, greeting, rdp)| describe(ip, greeting, rdp, &spare))).await
}

/// Something that answered (over ssh with this greeting), with its name, what
/// it is and what to add it by.
async fn describe(ip: Ipv4Addr, greeting: Option<String>, rdp: bool, spare: &Arc<Semaphore>) -> NetworkHost {
    let windows = greeting.as_deref().is_none_or(|g| g.to_ascii_lowercase().contains("windows"));
    let told = greeting.as_deref().filter(|_| !windows).and_then(from_greeting);
    let (cert, reverse, web) = tokio::join!(
        async { if windows && rdp { look_up(spare, move || rdp_name(ip)).await } else { None } },
        look_up(spare, move || reverse_name(ip)),
        // A greeting that says nothing, or Linux: a firewall's web page says
        // more (a UniFi gateway greets as the Debian it runs).
        async { if !windows && told.is_none_or(|(kind, _)| kind == Kind::Linux) { look_up(spare, move || web_certificate(ip)).await } else { None } },
    );
    let (kind, make) = web.as_deref().and_then(from_certificate).or(told).unzip();
    let name = cert.as_deref().or(reverse.as_deref()).and_then(|n| n.split('.').next()).filter(|n| !n.is_empty()).map(str::to_string);
    // A name stays when its address changes: the first one leading here.
    let mut host = ip.to_string();
    let mut names: Vec<String> = name.iter().map(|n| format!("{n}.local")).chain(reverse.filter(|r| r.contains('.') && !r.ends_with(".local"))).collect();
    // Only Windows answers for a .local name without being in Bonjour's list:
    // for the others, the wait for one comes last.
    if !windows {
        names.reverse();
    }
    for candidate in names {
        if leads_to(&candidate, ip, spare).await {
            host = candidate;
            break;
        }
    }
    NetworkHost { name: name.unwrap_or_else(|| ip.to_string()), host, addresses: vec![ip.to_string()], ssh: greeting.is_some(), mac: false, windows, kind, make: make.flatten() }
}

/// Runs something that blocks and opens a file, in its turn. One given up on
/// keeps its turn until it ends: its file is still open.
async fn look_up<T: Send + 'static>(spare: &Arc<Semaphore>, f: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    let turn = spare.clone().acquire_owned().await.ok()?;
    let work = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        f()
    });
    tokio::time::timeout(Duration::from_secs(3), work).await.ok()?.ok()?
}

async fn leads_to(name: &str, ip: Ipv4Addr, spare: &Arc<Semaphore>) -> bool {
    let name = name.to_string();
    look_up(spare, move || (name.as_str(), SSH).to_socket_addrs().ok()).await.is_some_and(|mut found| found.any(|a| a.ip() == IpAddr::V4(ip)))
}

/// This computer's address on the network it reaches others through (the
/// socket only picks a route: nothing is sent). None off a private network.
fn this_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("1.1.1.1:53").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if ip.is_private() && on_a_lan(ip) => Some(ip),
        _ => None,
    }
}

/// Every address this computer has: on Wi-Fi and Ethernet at once, it would
/// find itself.
#[cfg(unix)]
pub fn my_addresses() -> Vec<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills in `list`, freed below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut mine = Vec::new();
    let mut at = list;
    while !at.is_null() {
        // SAFETY: `at` is an entry of the list getifaddrs made, and an
        // AF_INET address is a sockaddr_in.
        let ifa = unsafe { &*at };
        if !ifa.ifa_addr.is_null() && i32::from(unsafe { (*ifa.ifa_addr).sa_family }) == libc::AF_INET {
            mine.push(Ipv4Addr::from(u32::from_be(unsafe { (*ifa.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr })));
        }
        at = ifa.ifa_next;
    }
    // SAFETY: `list` came from getifaddrs and isn't used after.
    unsafe { libc::freeifaddrs(list) };
    mine
}

#[cfg(not(unix))]
pub fn my_addresses() -> Vec<Ipv4Addr> {
    // Windows answers an empty name with all of this computer's addresses.
    let all = ("", 0).to_socket_addrs().into_iter().flatten().filter_map(|a| match a.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    });
    this_address().into_iter().chain(all).collect()
}

/// Whether an address is a local network's (Wi-Fi, Ethernet), not a VPN
/// tunnel's: the computers around that one are someone else's network.
#[cfg(unix)]
fn on_a_lan(me: Ipv4Addr) -> bool {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills in `list`, freed below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return false;
    }
    let mut lan = false;
    let mut at = list;
    while !at.is_null() {
        // SAFETY: `at` is an entry of the list getifaddrs made, and an
        // AF_INET address is a sockaddr_in.
        let ifa = unsafe { &*at };
        let mine = !ifa.ifa_addr.is_null()
            && i32::from(unsafe { (*ifa.ifa_addr).sa_family }) == libc::AF_INET
            && Ipv4Addr::from(u32::from_be(unsafe { (*ifa.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr })) == me;
        if mine {
            let flags = ifa.ifa_flags as libc::c_int;
            lan = flags & libc::IFF_BROADCAST != 0 && flags & libc::IFF_POINTOPOINT == 0;
            break;
        }
        at = ifa.ifa_next;
    }
    // SAFETY: `list` came from getifaddrs and isn't used after.
    unsafe { libc::freeifaddrs(list) };
    lan
}

#[cfg(not(unix))]
fn on_a_lan(_: Ipv4Addr) -> bool {
    true
}

/// How many connections to have open at once, within the files this process
/// may have open (a Mac app gets 256).
#[cfg(unix)]
fn sockets_to_spare() -> usize {
    let mut limit = libc::rlimit { rlim_cur: 256, rlim_max: 256 };
    // SAFETY: getrlimit only writes the struct it's given.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        limit.rlim_cur = 256;
    }
    let open = std::fs::read_dir(if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" }).map(|d| d.count()).unwrap_or(64);
    let spare = limit.rlim_cur.saturating_sub(open as libc::rlim_t + 64).min(256);
    (spare as usize).max(16)
}

#[cfg(not(unix))]
fn sockets_to_spare() -> usize {
    256
}

/// Connects, or fails: a refusal at once, silence after `ANSWER`.
async fn connect(ip: Ipv4Addr, port: u16) -> std::io::Result<tokio::net::TcpStream> {
    tokio::time::timeout(ANSWER, tokio::net::TcpStream::connect((ip, port))).await?
}

async fn answers(ip: Ipv4Addr, port: u16, spare: &Semaphore) -> bool {
    let Ok(_turn) = spare.acquire().await else { return false };
    connect(ip, port).await.is_ok()
}

/// What answers on ssh's port: its greeting ("SSH-2.0-OpenSSH_for_Windows_9.5"),
/// or "" from something that doesn't greet like ssh. None: nothing answers.
async fn ssh_greeting(ip: Ipv4Addr, spare: &Semaphore) -> Option<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _turn = spare.acquire().await.ok()?;
    // Silence is asked again: the first time, something that hasn't been heard
    // from in a while can take too long to be found on the network.
    let mut stream = match connect(ip, SSH).await {
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => connect(ip, SSH).await.ok()?,
        other => other.ok()?,
    };
    let mut greeting = Vec::new();
    let read = async {
        let mut buf = [0u8; 256];
        while !greeting.contains(&b'\n') && greeting.len() < 256 {
            match stream.read(&mut buf).await {
                Ok(n) if n > 0 => greeting.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), read).await;
    let line = String::from_utf8_lossy(&greeting).lines().next().unwrap_or("").trim().to_string();
    if !line.starts_with("SSH-") {
        return Some(String::new());
    }
    // Greeted back before leaving, so its log says the client closed rather
    // than that one never said who it was.
    let _ = tokio::time::timeout(Duration::from_millis(300), stream.write_all(b"SSH-2.0-Muxin\r\n")).await;
    Some(line)
}

/// A PC's name from its Remote Desktop certificate, which Windows makes for
/// itself under the PC's name. Only the certificate is read: the connection
/// ends with the handshake.
fn rdp_name(ip: Ipv4Addr) -> Option<String> {
    use std::io::{Read, Write};
    let mut sock = std::net::TcpStream::connect_timeout(&SocketAddr::from((ip, RDP)), ANSWER).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    sock.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    // An X.224 connection request asking for TLS (or CredSSP, which starts with it).
    sock.write_all(&[3, 0, 0, 19, 14, 0xE0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 3, 0, 0, 0]).ok()?;
    let mut head = [0u8; 4];
    sock.read_exact(&mut head).ok()?;
    let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
    if head[0] != 3 || !(19..=64).contains(&len) {
        return None;
    }
    let mut reply = vec![0u8; len - 4];
    sock.read_exact(&mut reply).ok()?;
    // A negotiation response (2), not a failure (3), choosing a protocol that
    // starts with TLS (0 is plain RDP).
    let chosen = u32::from_le_bytes(reply.get(11..15)?.try_into().ok()?);
    if reply.get(7) != Some(&2) || chosen == 0 {
        return None;
    }
    common_name(&certificate(sock, ip)?)
}

/// The certificate of a device's web page, read the same way.
fn web_certificate(ip: Ipv4Addr) -> Option<Vec<u8>> {
    let sock = std::net::TcpStream::connect_timeout(&SocketAddr::from((ip, HTTPS)), ANSWER).ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    sock.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    certificate(sock, ip)
}

/// The certificate at the other end, from a TLS handshake and nothing more.
fn certificate(mut sock: std::net::TcpStream, ip: Ipv4Addr) -> Option<Vec<u8>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = AnyCertificate(provider.signature_verification_algorithms);
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let mut tls = rustls::ClientConnection::new(Arc::new(config), ServerName::IpAddress(IpAddr::V4(ip).into())).ok()?;
    for _ in 0..16 {
        if !tls.is_handshaking() {
            break;
        }
        tls.complete_io(&mut sock).ok()?;
    }
    Some(tls.peer_certificates()?.first()?.as_ref().to_vec())
}

/// Takes any certificate: it's only read for what it says of the device.
#[derive(Debug)]
struct AnyCertificate(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A certificate's subject's common name: the last one in it, after the issuer's.
fn common_name(der: &[u8]) -> Option<String> {
    const CN: [u8; 5] = [0x06, 0x03, 0x55, 0x04, 0x03];
    let at = der.windows(CN.len()).rposition(|w| w == CN)? + CN.len();
    let (&tag, rest) = der.get(at..)?.split_first()?;
    let (&len, rest) = rest.split_first()?;
    if len >= 0x80 {
        return None;
    }
    let value = rest.get(..usize::from(len))?;
    let name = match tag {
        // BMPString: UTF-16.
        0x1E => String::from_utf16(&value.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok()?,
        // UTF8String, PrintableString, T61String, IA5String.
        0x0C | 0x13 | 0x14 | 0x16 => String::from_utf8(value.to_vec()).ok()?,
        _ => return None,
    };
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// The network's name for an address ("evo-t2s.lan", from the router), if it
/// has one.
#[cfg(unix)]
fn reverse_name(ip: Ipv4Addr) -> Option<String> {
    // SAFETY: a zeroed sockaddr_in is a valid one to fill in.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_addr.s_addr = u32::from(ip).to_be();
    #[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
    {
        addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    let mut host = [0 as libc::c_char; 256];
    // SAFETY: getnameinfo reads `addr` and writes a terminated string of at
    // most `host.len()` bytes into `host`.
    let rc = unsafe {
        libc::getnameinfo(
            (&addr as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            host.as_mut_ptr(),
            host.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            libc::NI_NAMEREQD,
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: getnameinfo succeeded, so `host` holds a terminated string.
    let name = unsafe { std::ffi::CStr::from_ptr(host.as_ptr()) }.to_string_lossy().trim_end_matches('.').to_string();
    (!name.is_empty() && name.parse::<IpAddr>().is_err()).then_some(name)
}

#[cfg(not(unix))]
fn reverse_name(_: Ipv4Addr) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speakers_and_phones_are_not_machines() {
        assert!(not_a_computer("AudioAccessory5,1", Some("0x62792")));
        assert!(not_a_computer("AppleTV11,1", None));
        assert!(not_a_computer("iPhone15,2", None));
        assert!(!not_a_computer("MacBookPro18,3", None));
        assert!(!not_a_computer("", None));
    }

    /// Recent iPads and Macs both leave their model out; their flags differ
    /// (as seen on a real network: three Macs 0x20000, an iPad 0x10000).
    #[test]
    fn an_ipad_without_its_model_is_not_a_mac() {
        assert!(not_a_computer("", Some("0x10000")));
        assert!(!not_a_computer("", Some("0x20000")));
        assert!(!not_a_computer("", Some("0x62792")));
        // Flags that don't read as a number: as before, a Mac.
        assert!(!not_a_computer("", Some("x")));
    }

    fn host(name: &str, ip: &str, ssh: bool) -> NetworkHost {
        NetworkHost { name: name.into(), host: format!("{name}.local"), addresses: vec![ip.into()], ssh, mac: false, windows: false, kind: None, make: None }
    }

    #[test]
    fn windows_pcs_join_what_bonjour_found() {
        let found = vec![host("umbrel", "192.168.1.5", true), host("Studio", "192.168.1.6", false)];
        let pc = NetworkHost { windows: true, ..host("EVO-T2S", "192.168.1.7", false) };
        // One Bonjour already lists by its address stays as Bonjour has it.
        let xrdp = NetworkHost { windows: true, ..host("umbrel-rdp", "192.168.1.5", false) };
        let all = with_asked(found, vec![pc, xrdp]);
        let names: Vec<&str> = all.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["umbrel", "EVO-T2S", "Studio"]);
        assert!(all[1].windows && !all[0].windows);
    }

    #[test]
    fn greetings_say_what_answers() {
        let cisco = Some((Kind::Network, Some("Cisco")));
        assert_eq!(from_greeting("SSH-2.0-Cisco-1.25"), cisco);
        assert_eq!(from_greeting("SSH-1.99-Cisco-1.25"), cisco);
        assert_eq!(from_greeting("SSH-2.0-ROSSSH"), Some((Kind::Network, Some("MikroTik"))));
        assert_eq!(from_greeting("SSH-2.0-OpenSSH_9.6p1 Ubuntu-3ubuntu13.5"), Some((Kind::Linux, None)));
        // Fedora, a Mac, FreeBSD's firewalls: it could be any. An access
        // point or a small Linux computer, too.
        assert_eq!(from_greeting("SSH-2.0-dropbear_2025.89"), None);
        assert_eq!(from_greeting("SSH-2.0-OpenSSH_9.9"), None);
    }

    #[test]
    fn firewalls_show_by_their_web_certificate() {
        let own = |name: &str| from_certificate(&made_certificate(name, name));
        assert_eq!(own("Fortinet"), Some((Kind::Firewall, Some("Fortinet"))));
        assert_eq!(own("pfSense webConfigurator Self-Signed Certificate"), Some((Kind::Firewall, Some("pfSense"))));
        // Cloud Keys and other consoles use it too, not only gateways.
        assert_eq!(own("unifi.local"), Some((Kind::Network, Some("UniFi"))));
        assert_eq!(own("nas.example.com"), None);
        assert_eq!(from_certificate(b""), None);
        assert_eq!(from_certificate(b"\x30\x84\xff\xff\xff\xffpfSense"), None);
    }

    #[test]
    fn a_servers_certificate_from_a_firewalls_authority_is_a_servers() {
        for authority in ["OPNsense CA", "pfSense internal CA", "Fortinet"] {
            assert_eq!(from_certificate(&made_certificate(authority, "nas.home.arpa")), None, "{authority}");
        }
        assert_eq!(from_certificate(&made_certificate("Home CA", "OPNsense.localdomain")), Some((Kind::Firewall, Some("OPNsense"))));
    }

    /// The start of an X.509 certificate, up to its public key, which isn't read.
    fn made_certificate(issuer: &str, subject: &str) -> Vec<u8> {
        fn element(tag: u8, content: &[u8]) -> Vec<u8> {
            // Lengths in two bytes, as in real ones.
            [&[tag, 0x82, (content.len() >> 8) as u8, content.len() as u8][..], content].concat()
        }
        let name = |cn: &str| element(0x30, &element(0x31, &element(0x30, &[&[0x06, 0x03, 0x55, 0x04, 0x03][..], &element(0x0c, cn.as_bytes())].concat())));
        let parts = [element(0xa0, &[0x02, 0x01, 0x02]), element(0x02, &[1]), element(0x30, &[]), name(issuer), element(0x30, &[]), name(subject), element(0x30, &[])];
        element(0x30, &element(0x30, &parts.concat()))
    }

    #[test]
    fn a_mac_that_answered_ssh_has_it_on() {
        let mac = NetworkHost { mac: true, ..host("Studio", "192.168.1.6", false) };
        let all = with_asked(vec![mac], vec![host("192.168.1.6", "192.168.1.6", true)]);
        assert_eq!(all.len(), 1);
        assert!(all[0].ssh && all[0].mac);
        assert_eq!(all[0].name, "Studio");
    }

    /// More lookups than turns: they wait, and one given up on keeps its own.
    #[tokio::test]
    async fn lookups_take_turns() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (spare, now, most) = (Arc::new(Semaphore::new(2)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let all = futures::future::join_all((0..10).map(|i| {
            let (now, most, spare) = (now.clone(), most.clone(), spare.clone());
            async move {
                look_up(&spare, move || {
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(10));
                    now.fetch_sub(1, Ordering::SeqCst);
                    Some(i)
                })
                .await
            }
        }))
        .await;
        assert_eq!(all.into_iter().flatten().sum::<i32>(), 45);
        assert!(most.load(Ordering::SeqCst) <= 2);
    }

    #[test]
    fn network_equipment_comes_last_and_says_what_it_is() {
        let switch = NetworkHost { kind: Some(Kind::Network), make: Some("Cisco"), ..host("core", "192.168.1.2", true) };
        let linux = NetworkHost { kind: Some(Kind::Linux), ..host("db", "192.168.1.3", true) };
        // Bonjour has this one already: it learns what it is.
        let nas = NetworkHost { kind: Some(Kind::Linux), ..host("192.168.1.4", "192.168.1.4", true) };
        let all = with_asked(vec![host("Studio", "192.168.1.6", false), host("nas", "192.168.1.4", true)], vec![switch, linux, nas]);
        let names: Vec<&str> = all.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["db", "nas", "Studio", "core"]);
        assert_eq!(all[1].kind, Some(Kind::Linux));
        assert_eq!(all[3].equipment().as_deref(), Some("Cisco network device"));
        assert_eq!(all[0].equipment(), None);
        let json = serde_json::to_value(&all[3]).unwrap();
        assert_eq!((json["kind"].as_str(), json["make"].as_str()), (Some("network"), Some("Cisco")));
    }

    /// A Remote Desktop certificate Windows makes for itself: issuer and
    /// subject both CN=EVO-T2S. Built by hand around the parts read.
    #[test]
    fn reads_the_subjects_common_name() {
        let name = |tag: u8, value: &[u8]| [&[0x30, 0x0c + value.len() as u8, 0x31, 0x0a + value.len() as u8, 0x30, 0x08 + value.len() as u8, 0x06, 0x03, 0x55, 0x04, 0x03, tag, value.len() as u8][..], value].concat();
        let cert = [name(0x0c, b"Corp CA"), vec![0x30, 0x00], name(0x0c, b"EVO-T2S")].concat();
        assert_eq!(common_name(&cert).as_deref(), Some("EVO-T2S"));
        let bmp: Vec<u8> = "PC-1".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(common_name(&name(0x1e, &bmp)).as_deref(), Some("PC-1"));
        assert_eq!(common_name(b"no name here"), None);
    }
}
