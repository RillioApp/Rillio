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
use std::net::IpAddr;
use std::time::Duration;

use url::{Host, Url};

/// At most this many of a source's own trackers are kept (the first ones, in
/// the source's order). Real addon streams carry a handful.
pub const MAX_OWN_TRACKERS: usize = 32;
/// A longer tracker url is refused. Real announce urls are well under 200.
pub const MAX_TRACKER_URL_LEN: usize = 512;
/// The longest the vetting waits on one name's resolution (all of a
/// source's trackers resolve at once). A name not resolved by then is refused.
pub const TRACKER_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Which addresses a source's own trackers may point at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackerReach {
    /// Public addresses only (the app).
    Public,
    /// Public addresses and this machine's loopback: an engine built
    /// local-only, whose tests run their trackers on 127.0.0.1. Private and
    /// link-local addresses stay refused.
    PublicAndLoopback,
}

/// Why a tracker was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    TooLong,
    NotAUrl,
    Scheme(String),
    NoHost,
    Blocked(IpAddr),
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
    let loopback_ok = reach == TrackerReach::PublicAndLoopback && ip.is_loopback();
    if crate::ssrf::is_blocked_ip(ip) && !loopback_ok {
        return Err(Refused::Blocked(ip));
    }
    Ok(())
}

/// Every address the url's host stands for must be allowed.
async fn check_destination(url: &Url, reach: TrackerReach) -> Result<(), Refused> {
    match url.host() {
        None => Err(Refused::NoHost),
        Some(Host::Ipv4(v4)) => check_ip(IpAddr::V4(v4), reach),
        Some(Host::Ipv6(v6)) => check_ip(IpAddr::V6(v6), reach),
        Some(Host::Domain(name)) => {
            // The port does not matter for the lookup.
            let addrs: Vec<IpAddr> = tokio::net::lookup_host((name, 0))
                .await
                .map_err(|_| Refused::Unresolved)?
                .map(|a| a.ip())
                .collect();
            if addrs.is_empty() {
                return Err(Refused::Unresolved);
            }
            addrs.into_iter().try_for_each(|ip| check_ip(ip, reach))
        }
    }
}

/// One tracker's verdict, the network part included.
pub async fn vet(raw: &str, reach: TrackerReach) -> Result<Url, Refused> {
    let url = check_form(raw)?;
    check_destination(&url, reach).await?;
    Ok(url)
}

/// The source's own trackers that may be announced to, in its order: `dht:`
/// sources and blanks skipped, `tracker:` prefixes removed, the ones in
/// `always` (the engine's defaults, announced to anyway) and repeats
/// (compared on the parsed, lowercased url) dropped, then each vetted, and
/// the first [`MAX_OWN_TRACKERS`] allowed ones kept.
pub async fn vetted(own: &[String], always: &[&str], reach: TrackerReach) -> Vec<String> {
    let always: HashSet<String> = always.iter().map(|t| t.to_ascii_lowercase()).collect();
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for raw in own {
        let Some(tracker) = as_tracker(raw) else { continue };
        match check_form(tracker) {
            Err(why) => tracing::warn!("tracker {tracker:.80}: refused ({why:?})"),
            Ok(url) => {
                let key = url.as_str().to_ascii_lowercase();
                if !always.contains(&key) && seen.insert(key) {
                    candidates.push((tracker.to_owned(), url));
                }
            }
        }
    }
    let verdicts = futures_util::future::join_all(candidates.iter().map(|(_, url)| async move {
        tokio::time::timeout(TRACKER_RESOLVE_TIMEOUT, check_destination(url, reach))
            .await
            .unwrap_or(Err(Refused::Unresolved))
    }))
    .await;
    let mut kept = Vec::new();
    for ((tracker, _), verdict) in candidates.into_iter().zip(verdicts) {
        let verdict = verdict.and_then(|()| if kept.len() < MAX_OWN_TRACKERS { Ok(()) } else { Err(Refused::OverCap) });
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
    async fn a_local_only_engine_may_use_loopback_but_still_not_the_lan() {
        assert!(one("udp://127.0.0.1:6969/announce", TrackerReach::PublicAndLoopback).await.is_ok());
        assert_eq!(
            one("udp://192.168.1.1:6969/announce", TrackerReach::PublicAndLoopback).await,
            Err(Refused::Blocked("192.168.1.1".parse().unwrap()))
        );
    }

    #[tokio::test]
    async fn trackers_past_the_count_bound_are_dropped() {
        let own: Vec<String> = (0..MAX_OWN_TRACKERS + 8).map(|i| format!("udp://93.184.216.34:{}/announce", 1000 + i)).collect();
        let kept = vetted(&own, &[], TrackerReach::Public).await;
        assert_eq!(kept, own[..MAX_OWN_TRACKERS].to_vec(), "the first ones, in order");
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
