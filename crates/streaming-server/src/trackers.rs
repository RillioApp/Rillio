//! A source's own trackers, vetted before anything announces to them.
//!
//! They arrive from outside: an addon stream's peer sources on the stream
//! url (`?tr=`, as the core puts them, `tracker:udp://...` and `dht:<ih>`),
//! a `/create` body's `tracker:` sources, and the recovery record librqbit
//! persisted from an earlier add. An announce is an outbound request the
//! engine makes on its own, so a tracker url is a request-forgery channel
//! like the media proxy's: one pointing at this machine or the LAN (a router
//! admin page, a local service) is refused with the same ranges
//! ([`crate::ssrf::is_blocked_ip`]). Only udp, http and https trackers are
//! kept, at most [`MAX_OWN_TRACKERS`] of them, each at most
//! [`MAX_TRACKER_URL_LEN`] long.
//!
//! What is refused never reaches the magnet, so it never reaches the
//! `.torrent` librqbit resolves and persists either. Every refusal is logged.
//!
//! A host name is resolved once here and every address checked. librqbit
//! resolves it again when it announces, so a name whose answer changes in
//! between (DNS rebinding) is not stopped by this check; an IP literal is.

use std::collections::HashSet;
use std::future::Future;
use std::net::IpAddr;
use std::time::Duration;

use url::{Host, Url};

/// At most this many of a source's own trackers are kept (the first ones, in
/// the source's order). Real addon streams carry a handful.
pub const MAX_OWN_TRACKERS: usize = 32;
/// A longer tracker url is refused. Real announce urls are well under 200.
pub const MAX_TRACKER_URL_LEN: usize = 512;
/// The longest the vetting of one source's trackers may take, all names
/// together (they resolve at once): a fresh stream's add waits on it, so it
/// bounds what the vetting can add to time-to-first-byte. A name not
/// resolved by then is refused.
pub const TRACKER_VET_DEADLINE: Duration = Duration::from_secs(2);

/// Which addresses a source's own trackers may point at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackerReach {
    /// Public addresses only (the app).
    Public,
    /// This machine's loopback only: an engine built local-only, whose tests
    /// run their trackers on 127.0.0.1 and which must reach nothing off the
    /// machine. A host name is refused without being looked up (a lookup is
    /// itself a query that may leave the machine).
    LoopbackOnly,
}

/// Why a tracker was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    TooLong,
    NotAUrl,
    Scheme(String),
    NoHost,
    Blocked(IpAddr),
    /// Off this machine, for an engine that may reach loopback only.
    OffMachine,
    Unresolved,
    OverCap,
}

/// The peer source a value names, once its `tracker:` prefix is off: a
/// tracker url to vet, or a source that is not a tracker at all.
fn as_tracker(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("dht:") {
        return None;
    }
    Some(raw.strip_prefix("tracker:").unwrap_or(raw))
}

/// Everything about one tracker that needs no network: length, url, scheme,
/// host. Returns the parsed url.
fn check_form(tracker: &str) -> Result<Url, Refused> {
    if tracker.len() > MAX_TRACKER_URL_LEN {
        return Err(Refused::TooLong);
    }
    let url = Url::parse(tracker).map_err(|_| Refused::NotAUrl)?;
    if !matches!(url.scheme(), "udp" | "http" | "https") {
        return Err(Refused::Scheme(url.scheme().to_owned()));
    }
    if url.host().is_none() {
        return Err(Refused::NoHost);
    }
    Ok(url)
}

fn check_ip(ip: IpAddr, reach: TrackerReach) -> Result<(), Refused> {
    match reach {
        TrackerReach::Public if crate::ssrf::is_blocked_ip(ip) => Err(Refused::Blocked(ip)),
        TrackerReach::Public => Ok(()),
        TrackerReach::LoopbackOnly if ip.is_loopback() => Ok(()),
        TrackerReach::LoopbackOnly => Err(Refused::OffMachine),
    }
}

/// The system resolver. `lookup_host` runs `getaddrinfo` on the blocking
/// pool the engine's dials and file work share, and a timeout drops only the
/// future, not the thread, which is why [`vetted`] resolves at most
/// [`MAX_OWN_TRACKERS`] names per source.
async fn system_resolve(name: String) -> std::io::Result<Vec<IpAddr>> {
    // The port does not matter for the lookup.
    Ok(tokio::net::lookup_host((name.as_str(), 0)).await?.map(|a| a.ip()).collect())
}

/// Every address the url's host stands for must be allowed.
async fn check_destination<F, Fut>(url: &Url, reach: TrackerReach, resolve: &F) -> Result<(), Refused>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<IpAddr>>>,
{
    match url.host() {
        None => Err(Refused::NoHost),
        Some(Host::Ipv4(v4)) => check_ip(IpAddr::V4(v4), reach),
        Some(Host::Ipv6(v6)) => check_ip(IpAddr::V6(v6), reach),
        Some(Host::Domain(name)) => match name.parse::<IpAddr>() {
            // A `udp://` url is not a "special" scheme to the url crate, so
            // its IPv4 literal arrives as a domain: an address is checked as
            // one, with no lookup.
            Ok(ip) => check_ip(ip, reach),
            Err(_) if reach == TrackerReach::LoopbackOnly => Err(Refused::OffMachine),
            Err(_) => {
                let addrs = resolve(name.to_owned()).await.map_err(|_| Refused::Unresolved)?;
                if addrs.is_empty() {
                    return Err(Refused::Unresolved);
                }
                addrs.into_iter().try_for_each(|ip| check_ip(ip, reach))
            }
        },
    }
}

/// One tracker's verdict, the network part included.
pub async fn vet(raw: &str, reach: TrackerReach) -> Result<Url, Refused> {
    let url = check_form(raw)?;
    tokio::time::timeout(TRACKER_VET_DEADLINE, check_destination(&url, reach, &system_resolve))
        .await
        .unwrap_or(Err(Refused::Unresolved))?;
    Ok(url)
}

/// The source's own trackers that may be announced to, in its order: `dht:`
/// sources and blanks skipped, `tracker:` prefixes removed, malformed ones,
/// the ones in `always` (the engine's defaults, announced to anyway) and
/// repeats (compared on the parsed, lowercased url) dropped, then the first
/// [`MAX_OWN_TRACKERS`] of what is left vetted, all at once, within
/// [`TRACKER_VET_DEADLINE`]. The rest are refused unresolved, so a source
/// listing thousands costs at most [`MAX_OWN_TRACKERS`] lookups.
pub async fn vetted<S: AsRef<str>>(own: &[String], always: &[S], reach: TrackerReach) -> Vec<String> {
    vetted_with(own, always, reach, system_resolve).await
}

async fn vetted_with<S, F, Fut>(own: &[String], always: &[S], reach: TrackerReach, resolve: F) -> Vec<String>
where
    S: AsRef<str>,
    F: Fn(String) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<IpAddr>>>,
{
    let always: HashSet<String> = always.iter().map(|t| t.as_ref().to_ascii_lowercase()).collect();
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut over_cap = 0usize;
    for raw in own {
        let Some(tracker) = as_tracker(raw) else { continue };
        match check_form(tracker) {
            Err(why) => tracing::warn!("tracker {tracker:.80}: refused ({why:?})"),
            Ok(url) => {
                let key = url.as_str().to_ascii_lowercase();
                if always.contains(&key) || !seen.insert(key) {
                    continue;
                }
                if candidates.len() < MAX_OWN_TRACKERS {
                    candidates.push((tracker.to_owned(), url));
                } else {
                    over_cap += 1;
                }
            }
        }
    }
    if over_cap > 0 {
        tracing::warn!("{over_cap} trackers past the first {MAX_OWN_TRACKERS}: refused ({:?})", Refused::OverCap);
    }
    let deadline = tokio::time::Instant::now() + TRACKER_VET_DEADLINE;
    let resolve = &resolve;
    let verdicts = futures_util::future::join_all(candidates.iter().map(|(_, url)| async move {
        tokio::time::timeout_at(deadline, check_destination(url, reach, resolve))
            .await
            .unwrap_or(Err(Refused::Unresolved))
    }))
    .await;
    let mut kept = Vec::new();
    for ((tracker, _), verdict) in candidates.into_iter().zip(verdicts) {
        match verdict {
            Ok(()) => kept.push(tracker),
            Err(why) => tracing::warn!("tracker {tracker:.80}: refused ({why:?})"),
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: &str = "udp://93.184.216.34:1337/announce";
    /// No engine defaults to leave out.
    const NO_DEFAULTS: &[&str] = &[];

    async fn one(raw: &str, reach: TrackerReach) -> Result<Url, Refused> {
        vet(raw, reach).await
    }

    #[tokio::test]
    async fn a_public_udp_http_or_https_tracker_is_kept() {
        for t in [PUBLIC, "http://93.184.216.34/announce", "https://[2606:2800:220:1::1]/announce"] {
            assert!(one(t, TrackerReach::Public).await.is_ok(), "{t}");
        }
    }

    #[tokio::test]
    async fn a_url_longer_than_the_bound_is_refused() {
        let long = format!("udp://93.184.216.34:1337/{}", "a".repeat(MAX_TRACKER_URL_LEN));
        assert_eq!(one(&long, TrackerReach::Public).await, Err(Refused::TooLong));
    }

    #[tokio::test]
    async fn something_that_is_not_a_url_is_refused() {
        assert_eq!(one("not a tracker", TrackerReach::Public).await, Err(Refused::NotAUrl));
    }

    #[tokio::test]
    async fn a_scheme_other_than_udp_http_https_is_refused() {
        for (t, s) in [("wss://93.184.216.34/announce", "wss"), ("file:///etc/passwd", "file"), ("ftp://93.184.216.34/", "ftp")] {
            assert_eq!(one(t, TrackerReach::Public).await, Err(Refused::Scheme(s.into())), "{t}");
        }
    }

    #[tokio::test]
    async fn a_loopback_tracker_is_refused() {
        assert_eq!(
            one("udp://127.0.0.1:6969/announce", TrackerReach::Public).await,
            Err(Refused::Blocked("127.0.0.1".parse().unwrap()))
        );
        assert_eq!(one("http://[::1]:80/announce", TrackerReach::Public).await, Err(Refused::Blocked("::1".parse().unwrap())));
    }

    #[tokio::test]
    async fn a_lan_tracker_is_refused() {
        for ip in ["192.168.1.1", "10.0.0.2", "172.16.5.4", "100.64.0.1"] {
            assert_eq!(
                one(&format!("http://{ip}/announce"), TrackerReach::Public).await,
                Err(Refused::Blocked(ip.parse().unwrap())),
                "{ip}"
            );
        }
    }

    #[tokio::test]
    async fn a_link_local_tracker_is_refused() {
        assert_eq!(
            one("http://169.254.169.254/latest", TrackerReach::Public).await,
            Err(Refused::Blocked("169.254.169.254".parse().unwrap()))
        );
        assert_eq!(one("udp://[fe80::1]:6969", TrackerReach::Public).await, Err(Refused::Blocked("fe80::1".parse().unwrap())));
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_loopback_is_refused() {
        // `localhost` resolves from the hosts file, no network involved.
        assert!(matches!(one("udp://localhost:6969/announce", TrackerReach::Public).await, Err(Refused::Blocked(ip)) if ip.is_loopback()));
    }

    #[tokio::test]
    async fn a_name_that_does_not_resolve_is_refused() {
        // RFC 6761: `.invalid` never resolves.
        assert_eq!(one("udp://tracker.invalid:6969/announce", TrackerReach::Public).await, Err(Refused::Unresolved));
    }

    #[tokio::test]
    async fn a_local_only_engine_may_use_loopback_and_nothing_else() {
        assert!(one("udp://127.0.0.1:6969/announce", TrackerReach::LoopbackOnly).await.is_ok());
        assert!(one("http://[::1]:80/announce", TrackerReach::LoopbackOnly).await.is_ok());
        for t in ["udp://192.168.1.1:6969/announce", PUBLIC, "http://169.254.169.254/latest"] {
            assert_eq!(one(t, TrackerReach::LoopbackOnly).await, Err(Refused::OffMachine), "{t}");
        }
    }

    #[tokio::test]
    async fn a_local_only_engine_looks_no_name_up() {
        let own = vec!["udp://tracker.example:80/announce".to_owned(), "udp://localhost:6969/announce".to_owned()];
        let asked = std::sync::Mutex::new(Vec::new());
        let kept = vetted_with(&own, NO_DEFAULTS, TrackerReach::LoopbackOnly, recording_resolver(&asked)).await;
        assert!(kept.is_empty(), "a name may point anywhere: refused");
        assert!(asked.into_inner().unwrap().is_empty(), "and never looked up");
    }

    #[tokio::test]
    async fn trackers_past_the_count_bound_are_dropped() {
        let own: Vec<String> = (0..MAX_OWN_TRACKERS + 8).map(|i| format!("udp://93.184.216.34:{}/announce", 1000 + i)).collect();
        let kept = vetted(&own, NO_DEFAULTS, TrackerReach::Public).await;
        assert_eq!(kept, own[..MAX_OWN_TRACKERS].to_vec(), "the first ones, in order");
    }

    /// A resolver stub: records every name asked, answers a public address,
    /// and never answers a name starting with `slow`.
    fn recording_resolver(
        asked: &std::sync::Mutex<Vec<String>>,
    ) -> impl Fn(String) -> std::pin::Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>> + '_ {
        move |name: String| {
            asked.lock().unwrap().push(name.clone());
            Box::pin(async move {
                if name.starts_with("slow") {
                    std::future::pending::<()>().await;
                }
                Ok(vec!["93.184.216.34".parse().unwrap()])
            })
        }
    }

    #[tokio::test]
    async fn a_thousand_trackers_cost_at_most_the_cap_in_lookups() {
        let own: Vec<String> = (0..1000).map(|i| format!("tracker:udp://t{i}.example:80/announce")).collect();
        let asked = std::sync::Mutex::new(Vec::new());
        let kept = vetted_with(&own, NO_DEFAULTS, TrackerReach::Public, recording_resolver(&asked)).await;
        let asked = asked.into_inner().unwrap();
        assert_eq!(asked.len(), MAX_OWN_TRACKERS, "only the capped candidates are resolved");
        let first: Vec<String> = (0..MAX_OWN_TRACKERS).map(|i| format!("t{i}.example")).collect();
        assert_eq!(asked, first, "the first ones, in order");
        let expected: Vec<String> = own[..MAX_OWN_TRACKERS].iter().map(|t| t["tracker:".len()..].to_owned()).collect();
        assert_eq!(kept, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_not_resolved_by_the_deadline_is_refused_and_the_rest_are_kept() {
        let own = vec![
            "udp://fast1.example:80/announce".to_owned(),
            "udp://slow.example:80/announce".to_owned(),
            "udp://fast2.example:80/announce".to_owned(),
        ];
        let asked = std::sync::Mutex::new(Vec::new());
        let started = tokio::time::Instant::now();
        let kept = vetted_with(&own, NO_DEFAULTS, TrackerReach::Public, recording_resolver(&asked)).await;
        assert_eq!(kept, vec![own[0].clone(), own[2].clone()]);
        // Paused time: the vetting ended exactly at the one shared deadline.
        assert_eq!(started.elapsed(), TRACKER_VET_DEADLINE);
    }

    #[tokio::test]
    async fn sources_are_read_the_way_the_core_writes_them() {
        let own = vec![
            format!("dht:{}", "a".repeat(40)),
            format!("tracker:{PUBLIC}"),
            "  ".to_owned(),
            "UDP://93.184.216.34:1337/announce".to_owned(), // the same url again
            "udp://tracker.default.example:80/announce".to_owned(), // one of the defaults
            "udp://127.0.0.1:6969/announce".to_owned(), // refused
        ];
        let kept = vetted(&own, &["udp://tracker.default.example:80/announce"], TrackerReach::Public).await;
        assert_eq!(kept, vec![PUBLIC.to_owned()]);
    }
}
