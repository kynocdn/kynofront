//! The peer-block store — the upsert, the expiry, the sweep and the
//! clamp (issue #437).

use super::*;

fn ip(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    format!("{a}.{b}.{c}.{d}").parse().unwrap()
}

fn client() -> IpAddr {
    ip(203, 0, 113, 7)
}

/// A lease that ends in `secs` seconds.
fn lease(secs: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::Duration::seconds(secs)
}

#[test]
fn a_pushed_block_is_stored_for_its_site() {
    let list = PeerBlockList::new();
    list.push(
        client(),
        "example".into(),
        lease(600),
        429,
        Some("gw-02".into()),
    );

    assert_eq!(list.len(), 1);
    let block = list.get("example", client()).expect("the block is held");
    assert_eq!(block.site, "example");
    assert_eq!(block.status, 429);
    assert_eq!(block.source_node.as_deref(), Some("gw-02"));
    // The block applies to **one** site only.
    assert!(list.get("other", client()).is_none());
}

#[test]
fn the_second_push_of_a_block_overwrites_the_first() {
    let list = PeerBlockList::new();
    list.push(
        client(),
        "example".into(),
        lease(600),
        429,
        Some("gw-01".into()),
    );
    list.push(
        client(),
        "example".into(),
        lease(900),
        403,
        Some("gw-02".into()),
    );

    assert_eq!(list.len(), 1);
    let block = list.get("example", client()).expect("the block is held");
    assert_eq!(block.source_node.as_deref(), Some("gw-02"));
    assert_eq!(block.status, 403);
}

#[test]
fn a_push_leaves_the_other_blocks_alone() {
    // The dispatch is an **incremental** upsert: only the entries in
    // the body are touched.
    let list = PeerBlockList::new();
    list.push(ip(203, 0, 113, 1), "a".into(), lease(600), 429, None);
    list.push(ip(203, 0, 113, 2), "a".into(), lease(600), 429, None);
    list.push(ip(203, 0, 113, 3), "b".into(), lease(600), 429, None);

    list.push(ip(203, 0, 113, 9), "a".into(), lease(600), 429, None);

    assert_eq!(list.len(), 4);
    // The three existing ones are unchanged.
    assert!(list.get("a", ip(203, 0, 113, 1)).is_some());
    assert!(list.get("a", ip(203, 0, 113, 2)).is_some());
    assert!(list.get("b", ip(203, 0, 113, 3)).is_some());
}

#[test]
fn a_lease_is_clamped_to_an_hour() {
    // The console asks for a day; the node grants an hour. A console
    // must not be able to pin a client address on a node for ever.
    let list = PeerBlockList::new();
    let block = list.push(client(), "example".into(), lease(86_400), 429, None);

    let remaining = block.expires_at_wall - chrono::Utc::now();
    assert!(
        remaining.num_seconds() <= MAX_PEER_BLOCK_LEASE.as_secs() as i64,
        "the lease is clamped to {MAX_PEER_BLOCK_LEASE:?}, got {remaining:?}"
    );
    assert!(
        remaining.num_seconds() > MAX_PEER_BLOCK_LEASE.as_secs() as i64 - 30,
        "the clamped lease is still an hour, got {remaining:?}"
    );
}

#[test]
fn a_lease_in_the_past_is_stored_but_never_applies() {
    let list = PeerBlockList::new();
    let block = list.push(client(), "example".into(), lease(-60), 429, None);

    assert_eq!(list.len(), 1, "the block is stored");
    assert!(
        list.retry_after_at("example", client(), Instant::now())
            .is_none(),
        "an expired block never applies"
    );
    assert!(block.expires_at <= Instant::now());
}

#[test]
fn a_block_stops_applying_at_its_expiry() {
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(600), 429, None);

    let now = Instant::now();
    assert!(list.retry_after_at("example", client(), now).is_some());

    // The lease ends: the block is gone for the request path even
    // before the sweep removes it from the store.
    let later = now + Duration::from_secs(3601);
    assert!(
        list.retry_after_at("example", client(), later).is_none(),
        "an expired block does not apply"
    );
}

#[test]
fn the_remaining_lease_is_the_number_of_seconds_to_wait() {
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(600), 429, None);

    let now = Instant::now();
    let retry_after = list
        .retry_after_at("example", client(), now)
        .expect("the block applies");
    assert!(
        (595..=600).contains(&retry_after),
        "the remaining lease is about ten minutes, got {retry_after}"
    );
}

#[test]
fn a_lease_that_is_about_to_end_still_answers_one_second() {
    // A `Retry-After: 0` tells the client to come back at once.
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(3600), 429, None);

    let now = Instant::now();
    let almost_over = now + Duration::from_secs(3599);
    assert_eq!(
        list.retry_after_at("example", client(), almost_over),
        Some(1),
        "the remaining lease never drops below a second"
    );
}

#[test]
fn the_sweep_drops_the_expired_blocks() {
    let list = PeerBlockList::new();
    list.push(ip(203, 0, 113, 1), "a".into(), lease(600), 429, None);
    list.push(ip(203, 0, 113, 2), "a".into(), lease(-60), 429, None);

    let now = Instant::now();
    assert_eq!(list.sweep(now), 1);
    assert_eq!(list.len(), 1);
    assert!(list.get("a", ip(203, 0, 113, 1)).is_some());
    assert!(list.get("a", ip(203, 0, 113, 2)).is_none());
}

#[test]
fn a_revoked_block_is_gone_and_the_revoke_is_idempotent() {
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(600), 429, None);

    assert!(list.remove("example", client()), "the block was there");
    assert!(list.get("example", client()).is_none());
    // The second revoke changes nothing and does not fail.
    assert!(!list.remove("example", client()));
    assert_eq!(list.len(), 0);
}

#[test]
fn a_block_of_one_site_does_not_block_another() {
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(600), 429, None);

    assert!(
        list.retry_after_at("other", client(), Instant::now())
            .is_none(),
        "a peer block applies to one site only"
    );
}

#[test]
fn the_store_reads_without_a_lock() {
    // The request path's read is an `ArcSwap::load()` plus a hash
    // lookup: it never blocks a writer.
    let list = PeerBlockList::new();
    list.push(client(), "example".into(), lease(600), 429, None);
    let now = Instant::now();
    for _ in 0..1000 {
        assert!(list.retry_after_at("example", client(), now).is_some());
        assert!(list.retry_after_at("other", client(), now).is_none());
    }
}

#[test]
fn a_concurrent_writer_never_loses_another_writers_update() {
    // The console's push and the publisher's sweep are two writers of
    // the same map. A read-modify-write that is not atomic between
    // the writers loses an update: a block the console just pushed
    // disappears, and a block the console just revoked comes back.
    //
    // The client the node then fails to enforce is exactly the client
    // the fleet decided to block, so the writers must be serialised.
    let list = std::sync::Arc::new(PeerBlockList::new());
    const PER_WRITER: usize = 150;

    let push = |site: &'static str, seed: u8| {
        let list = std::sync::Arc::clone(&list);
        std::thread::spawn(move || {
            for i in 0..PER_WRITER {
                let ip = IpAddr::from([10, seed, (i >> 8) as u8, (i & 0xff) as u8]);
                list.push(ip, site.into(), lease(600), 429, None);
            }
        })
    };

    // The third writer is the publisher's sweep. It gives itself
    // something to drop, so it really clones the map and swaps it.
    let sweeper = {
        let list = std::sync::Arc::clone(&list);
        std::thread::spawn(move || {
            for i in 0..PER_WRITER {
                let ip = IpAddr::from([10, 3, (i >> 8) as u8, (i & 0xff) as u8]);
                list.push(ip, "sweep".into(), lease(-600), 429, None);
                list.sweep(Instant::now());
            }
        })
    };

    let a = push("a", 1);
    let b = push("b", 2);
    a.join().expect("the first writer");
    b.join().expect("the second writer");
    sweeper.join().expect("the sweeper");

    let mut missing = Vec::new();
    for (site, seed) in [("a", 1u8), ("b", 2u8)] {
        for i in 0..PER_WRITER {
            let ip = IpAddr::from([10, seed, (i >> 8) as u8, (i & 0xff) as u8]);
            if list.get(site, ip).is_none() {
                missing.push(format!("{site} {ip}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "{} of the pushed blocks were lost to a concurrent writer: {missing:?}",
        missing.len()
    );
}

#[test]
fn the_store_does_not_grow_without_a_bound() {
    // The lease bounds how **long** a block lives, not how many there
    // are: without a count bound a console could grow the store
    // without limit inside a single lease window.
    let list = PeerBlockList::new();
    let blocks: Vec<PeerBlock> = (0..MAX_PEER_BLOCKS)
        .map(|i| {
            PeerBlock::new(
                IpAddr::from([10, 0, (i >> 8) as u8, (i & 0xff) as u8]),
                "example".into(),
                lease(600),
                429,
                None,
            )
        })
        .collect();
    list.extend(blocks);
    assert_eq!(
        list.len(),
        MAX_PEER_BLOCKS,
        "the store holds the whole batch"
    );

    // One block more, and the store drops the one that ends first —
    // it is the least valuable, because it stops applying on its own
    // in a moment.
    let short = PeerBlock::new(
        IpAddr::from([10, 1, 0, 1]),
        "example".into(),
        lease(1),
        429,
        None,
    );
    let short_ip = short.ip;
    list.extend([short]);
    assert_eq!(
        list.len(),
        MAX_PEER_BLOCKS,
        "the store does not grow past its bound"
    );
    assert!(
        list.get("example", short_ip).is_none(),
        "the block whose lease ends first is the one that goes"
    );
}
