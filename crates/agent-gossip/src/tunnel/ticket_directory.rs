//! Advertising an a2a ticket into a directory and discovering it there — the
//! `--advertise` / `a2a discover` path. A directory is itself a well-known
//! mesh (derived from a name + lookups); the exposer joins it and re-broadcasts
//! a `{"ticket": "…", "label": "…"}` body on a timer, and a discoverer joins
//! the same directory, collects those ads, ages out silent ones, and hands the
//! chosen ticket back to `a2a connect`.
//!
//! The pure collector ([`TicketListings`]) is clock-injected and network-free
//! so it unit-tests without a mesh; the live sides ([`spawn_ticket_advertiser`]
//! / [`TicketDirectory`]) wrap it around a directory [`MeshSession`].

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::{Duration, Instant};

use anyhow::Result;
use habilis_network::ops::directory;
use habilis_network::protocol::{
    LookupOpts, LookupSet, MeshId, MeshName, Message, MessageBody, Nickname,
};
use habilis_network::runtime::CoHostPolicy;
use habilis_network::runtime::tuning::{directory_expiry, directory_private_for_test};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;

use super::a2a_ticket::A2aTicket;
use crate::a2a::status_update_params;
use crate::api::advertiser::Advertiser;
use crate::api::directory::Collector;
use crate::api::{MeshSession, directory as api_directory, event_sink};

/// Upper bound on live listings — the directory is an open public mesh, so a
/// flood of hostile ads must not grow the picker without bound.
const MAX_LISTINGS: usize = 256;

/// Longest label an ad may carry into a listing (a hostile ad must not become an
/// unbounded picker row).
const MAX_LABEL_CHARS: usize = 64;

/// A directory ad: the exposer's full ticket plus an optional human label.
/// Serialized as a JSON object; its `ticket` key is what tells it apart from a
/// mesh ad's `id` key, so the two never cross-parse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TicketAd {
    pub ticket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl TicketAd {
    /// Render this ad as a [`MessageBody`] for broadcast on the directory.
    ///
    /// # Errors
    /// The label carries a control character or the JSON exceeds the body cap.
    pub(crate) fn to_body(&self) -> Result<MessageBody> {
        Ok(MessageBody::try_new(&serde_json::to_string(self)?)?)
    }

    fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }
}

/// One live ticket entry.
#[derive(Debug, Clone)]
pub(crate) struct TicketListing {
    pub ticket: String,
    pub label: Option<String>,
    /// `true` when the ticket carries the password flag — the ad alone does not
    /// redeem it.
    pub password: bool,
    last_seen: Instant,
}

/// The pure, network-free ticket collector.
#[derive(Debug, Default)]
pub(crate) struct TicketListings {
    entries: HashMap<String, TicketListing>,
}

impl TicketListings {
    /// Process one directory message body. A valid [`TicketAd`] whose ticket
    /// decodes as an a2a ticket refreshes liveness. The events are what a reader
    /// of the listings must hear: `Lost` for the listing that a new ticket evicts at
    /// the cap, then `Found` for a new ticket or a changed label. There is none for
    /// an unchanged re-ad, a non-a2a ticket, or an unparseable body.
    pub(crate) fn note(&mut self, body: &str, now: Instant) -> Vec<TicketDirectoryEvent> {
        let Some(ad) = TicketAd::parse(body) else {
            return Vec::new();
        };
        // The structural ticket decode is the validity gate (prefix + checksum).
        let Ok(A2aTicket { password, .. }) = A2aTicket::decode(&ad.ticket) else {
            return Vec::new();
        };
        let label: Option<String> = ad
            .label
            .map(|label| label.chars().take(MAX_LABEL_CHARS).collect());

        let mut events = Vec::new();
        if !self.entries.contains_key(&ad.ticket)
            && self.entries.len() >= MAX_LISTINGS
            && let Some((ticket, _)) = self
                .entries
                .iter()
                .min_by_key(|(_, listing)| listing.last_seen)
        {
            let stalest = ticket.clone();
            self.entries.remove(&stalest);
            events.push(TicketDirectoryEvent::Lost(stalest));
        }
        let found = match self.entries.entry(ad.ticket) {
            Entry::Occupied(occupied) => {
                let listing = occupied.into_mut();
                listing.last_seen = now;
                if listing.label == label {
                    None
                } else {
                    listing.label = label;
                    Some(listing.clone())
                }
            }
            Entry::Vacant(vacant) => {
                let ticket = vacant.key().clone();
                let listing = vacant.insert(TicketListing {
                    ticket,
                    label,
                    password,
                    last_seen: now,
                });
                Some(listing.clone())
            }
        };
        events.extend(found.map(TicketDirectoryEvent::Found));
        events
    }

    /// Record the ad that `frame` carries. An ad rides a broadcast chat frame, so the ad is the text of the
    /// payload, not the frame body: that body is a serialized A2A message.
    fn note_frame(&mut self, frame: &Message, now: Instant) -> Vec<TicketDirectoryEvent> {
        status_update_params::chat_text(frame)
            .map(|ad_text| self.note(&ad_text, now))
            .unwrap_or_default()
    }

    /// Drop every listing whose last ad is older than `ttl`, returning the
    /// tickets removed.
    pub(crate) fn expire(&mut self, ttl: Duration, now: Instant) -> Vec<String> {
        let mut expired = Vec::new();
        self.entries.retain(|ticket, listing| {
            let alive = now.duration_since(listing.last_seen) <= ttl;
            if !alive {
                expired.push(ticket.clone());
            }
            alive
        });
        expired
    }

    /// The current listings, sorted by label then ticket. Test-only: the live
    /// path streams `TicketDirectoryEvent`s rather than snapshotting.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<TicketListing> {
        let mut listings: Vec<TicketListing> = self.entries.values().cloned().collect();
        listings.sort_by(|left, right| {
            left.label
                .cmp(&right.label)
                .then_with(|| left.ticket.cmp(&right.ticket))
        });
        listings
    }
}

/// Advertise `ad` into `directory` on a timer, reachable over `lookups`. The
/// task runs until the caller drops the returned guard. A directory-join
/// failure logs and ends the task — the bridge keeps serving, just unlisted.
///
/// # Errors
/// The ad fails to serialize into a message body (a bad label).
pub(crate) fn spawn_ticket_advertiser(
    directory: MeshName,
    lookups: LookupOpts,
    ad: &TicketAd,
) -> Result<Advertiser> {
    // Validate/render once, eagerly — a bad label errors at spawn, not silently
    // every tick.
    let body = ad.to_body()?;
    Ok(Advertiser::spawn(api_directory::advertise(
        directory,
        lookups,
        crate::runtime_base(),
        move || body.clone(),
    )))
}

/// A ticket-directory change observed by a [`TicketDirectory`].
#[derive(Debug, Clone)]
pub(crate) enum TicketDirectoryEvent {
    /// A new ticket, or a listed ticket whose label changed.
    Found(TicketListing),
    Lost(String),
    /// The feed dropped this many events since the last one it sent, so the listing may be stale.
    EventsLost(u64),
}

impl event_sink::Evictable for TicketDirectoryEvent {
    fn is_lost(&self) -> bool {
        matches!(self, TicketDirectoryEvent::Lost(_))
    }

    fn events_lost(count: u64) -> Self {
        TicketDirectoryEvent::EventsLost(count)
    }
}

/// A live view of a directory's a2a ticket ads — the consumer side of
/// [`spawn_ticket_advertiser`]. Joins as a pure consumer, collects in the
/// background, and ages out silent publishers.
#[derive(Debug)]
pub(crate) struct TicketDirectory {
    // First, so that an implicit drop stops the collector before the session, as `close` does.
    collector: Collector,
    session: MeshSession,
}

impl TicketDirectory {
    /// Open directory `name` and collect a2a ticket ads over `lookups` — the
    /// same topic-coupling rule as mesh discovery: advertiser and discoverer
    /// meet only over the same lookups. Returns the directory and its event
    /// stream (`Found` / `Lost`).
    ///
    /// # Errors
    /// The directory session cannot be established.
    pub(crate) async fn open(
        name: &MeshName,
        lookups: LookupSet,
    ) -> Result<(Self, event_sink::EventReceiver<TicketDirectoryEvent>)> {
        let resolved =
            api_directory::resolve_lookups_or_public(!directory_private_for_test(), lookups);
        let mesh = directory::directory_mesh(name, resolved);
        let session =
            MeshSession::join_decoded(mesh, None, CoHostPolicy::Never, crate::runtime_base())
                .await?;
        let mut inbound = session.messages();
        let mut listings = TicketListings::default();
        let (events_tx, events_rx) = event_sink::event_feed();

        let collector = Collector::spawn(async move {
            let ttl = directory_expiry();
            let mut expiry = tokio::time::interval(ttl);
            expiry.tick().await; // eat the immediate first tick
            loop {
                tokio::select! {
                    received = inbound.recv() => match received {
                        Ok(message) => {
                            let now = Instant::now();
                            for event in listings.note_frame(&message, now) {
                                events_tx.publish(event);
                            }
                        }
                        // A slow consumer dropped inbound — listings self-heal on
                        // the next re-ad, so skip and continue.
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    },
                    _ = expiry.tick() => {
                        let now = Instant::now();
                        let lost = listings.expire(ttl, now);
                        for ticket in lost {
                            events_tx.publish(TicketDirectoryEvent::Lost(ticket));
                        }
                    }
                }
            }
        });

        Ok((Self { collector, session }, events_rx))
    }

    /// The directory session's `(mesh id, nickname)` — for `logging::attach`.
    pub(crate) fn session_identity(&self) -> (&MeshId, &Nickname) {
        (self.session.mesh_id(), self.session.nickname())
    }

    /// Leave the directory and stop collecting.
    ///
    /// # Errors
    /// Propagates a clean-shutdown error from [`MeshSession::leave`].
    pub(crate) async fn close(self) -> Result<()> {
        drop(self.collector);
        Ok(self.session.leave().await?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::{Duration, Instant};

    use habilis_network::protocol::{AppFrameParams, LookupOpts, MeshId, Message, Nickname};

    use super::{MAX_LISTINGS, TicketAd, TicketDirectoryEvent, TicketListings};
    use crate::a2a::{status_update_params, wire};
    use crate::tunnel::a2a_ticket::A2aTicket;
    use crate::tunnel::tests as fixtures;

    fn a2a_ticket(secret: u8, password: bool) -> String {
        A2aTicket {
            address: fixtures::sample_addr(secret),
            secret: habilis_network::protocol::TicketSecret::from([secret; 32]),
            lookups: LookupOpts::loopback(),
            password,
        }
        .encode()
    }

    fn ad_body(ticket: &str, label: Option<&str>) -> String {
        TicketAd {
            ticket: ticket.to_owned(),
            label: label.map(str::to_owned),
        }
        .to_body()
        .expect("an advert with a valid ticket always serializes to JSON")
        .as_str()
        .to_owned()
    }

    /// The frame that `MeshSession::broadcast` puts on the wire for `text`: the text is one part of an A2A
    /// message, and that message is the frame body.
    fn broadcast_frame(text: &str) -> Message {
        let mesh = MeshId::from("test");
        let payload = status_update_params::compose_broadcast(&mesh, text);
        let body = status_update_params::payload_body(&payload).expect("a text payload serializes");
        Message::new_app(
            &mesh,
            &Nickname::from("exposer"),
            AppFrameParams::new(wire::app_tag(wire::BROADCAST), None, None, body),
        )
    }

    #[test]
    fn an_ad_in_a_broadcast_frame_is_a_new_listing() {
        let ticket = a2a_ticket(7, false);
        let mut dir = TicketListings::default();

        let listing = dir.note_frame(
            &broadcast_frame(&ad_body(&ticket, Some("one"))),
            Instant::now(),
        );

        assert!(
            matches!(&listing[..], [TicketDirectoryEvent::Found(found)] if found.ticket == ticket),
            "the advertiser sends the ad through `MeshSession::broadcast`, so `a2a discover` never lists a bridge"
        );
    }

    #[test]
    fn mesh_ads_and_ticket_ads_never_cross_parse() {
        // A mesh ad has `id`; a ticket ad `ticket`.
        assert!(
            TicketAd::parse(r#"{"id":"abc","peers":2}"#).is_none(),
            "a non-listing ad does not parse"
        );
    }

    #[test]
    fn note_found_then_updated_then_expire_lost() {
        let ticket = a2a_ticket(7, false);
        let mut dir = TicketListings::default();
        let start = Instant::now();

        assert!(
            !dir.note(&ad_body(&ticket, Some("one")), start).is_empty(),
            "the first ad is a new listing"
        );
        assert!(
            dir.note(
                &ad_body(&ticket, Some("one")),
                start + Duration::from_secs(20)
            )
            .is_empty(),
            "an unchanged re-ad refreshes liveness without an event"
        );
        assert!(
            dir.note(
                &ad_body(&ticket, Some("two")),
                start + Duration::from_secs(30)
            )
            .len()
                == 1,
            "a changed label is an update"
        );
        assert_eq!(
            dir.snapshot()[0].label.as_deref(),
            Some("two"),
            "the listing label is the one advertised"
        );

        let lost = dir.expire(Duration::from_mins(1), start + Duration::from_secs(200));
        assert_eq!(lost, vec![ticket], "a lost listing is reported once");
        assert!(
            dir.snapshot().is_empty(),
            "the lost listing leaves the snapshot"
        );
    }

    fn numbered_ticket(number: usize) -> String {
        let mut secret = [0; 32];
        secret[..8].copy_from_slice(&number.to_le_bytes());
        A2aTicket {
            address: fixtures::sample_addr(1),
            secret: habilis_network::protocol::TicketSecret::from(secret),
            lookups: LookupOpts::loopback(),
            password: false,
        }
        .encode()
    }

    /// What a reader of the events holds.
    fn apply(listed: &mut BTreeSet<String>, event: TicketDirectoryEvent) {
        match event {
            TicketDirectoryEvent::Found(listing) => {
                listed.insert(listing.ticket);
            }
            TicketDirectoryEvent::Lost(ticket) => {
                assert!(
                    listed.remove(&ticket),
                    "a reader cannot drop a row that it never got"
                );
            }
            TicketDirectoryEvent::EventsLost(count) => {
                unreachable!("only the feed makes this event, and none runs here: {count}")
            }
        }
    }

    #[test]
    fn replaying_the_events_past_the_cap_gives_the_listings() {
        let mut dir = TicketListings::default();
        let start = Instant::now();
        let mut listed = BTreeSet::new();

        for number in 0..MAX_LISTINGS * 10 {
            let at = start + Duration::from_secs(u64::try_from(number).expect("a small count"));
            for event in dir.note(&ad_body(&numbered_ticket(number), None), at) {
                apply(&mut listed, event);
            }
        }

        let held: BTreeSet<String> = dir
            .snapshot()
            .into_iter()
            .map(|listing| listing.ticket)
            .collect();
        assert_eq!(
            held.len(),
            MAX_LISTINGS,
            "an ad is anyone's to send, so a flood must not grow the listings"
        );
        assert_eq!(
            listed, held,
            "a reader that adds on Found and removes on Lost holds what the directory holds"
        );
    }

    #[test]
    fn passworded_ticket_listing_carries_the_flag() {
        let ticket = a2a_ticket(5, true);
        let mut dir = TicketListings::default();
        dir.note(&ad_body(&ticket, Some("drop")), Instant::now());
        assert!(dir.snapshot()[0].password, "a password listing is flagged");
    }

    #[test]
    fn hostile_labels_are_truncated() {
        let ticket = a2a_ticket(9, false);
        let long = "x".repeat(10_000);
        let mut dir = TicketListings::default();
        dir.note(&ad_body(&ticket, Some(&long)), Instant::now());
        assert_eq!(
            dir.snapshot()[0].label.as_ref().map(String::len),
            Some(64),
            "the label is capped at 64 characters"
        );
    }

    #[test]
    fn junk_and_malformed_tickets_are_ignored() {
        let mut dir = TicketListings::default();
        assert!(
            dir.note("", Instant::now()).is_empty(),
            "an ad with no text lists nothing"
        );
        assert!(
            dir.note("not json", Instant::now()).is_empty(),
            "a note that is not json is ignored"
        );
        assert!(
            dir.note(r#"{"ticket":"not-a-real-token"}"#, Instant::now())
                .is_empty(),
            "a ticket that fails the checksum decode is dropped"
        );
        assert!(
            dir.snapshot().is_empty(),
            "an ignored note leaves the snapshot empty"
        );
    }
}

#[cfg(test)]
mod properties {
    use std::collections::HashMap;
    use std::time::Instant;

    use habilis_network::protocol::TicketSecret;
    use habilis_network_property::Property;

    use super::{MAX_LABEL_CHARS, TicketAd, TicketDirectoryEvent, TicketListings};
    use crate::property_input;
    use crate::tunnel::a2a_ticket::A2aTicket;
    use crate::tunnel::tests as fixtures;

    fn apply(held: &mut HashMap<String, Option<String>>, event: TicketDirectoryEvent) {
        match event {
            TicketDirectoryEvent::Found(listing) => {
                held.insert(listing.ticket, listing.label);
            }
            TicketDirectoryEvent::Lost(ticket) => {
                held.remove(&ticket);
            }
            TicketDirectoryEvent::EventsLost(count) => {
                panic!("only a full feed loses events, got {count}");
            }
        }
    }

    fn apply_all(held: &mut HashMap<String, Option<String>>, events: Vec<TicketDirectoryEvent>) {
        for event in events {
            apply(held, event);
        }
    }

    #[test]
    fn prop_the_events_of_any_ads_replay_to_the_listings() {
        let ticket = |number: u8| {
            A2aTicket {
                address: fixtures::sample_addr(number),
                secret: TicketSecret::from([number; 32]),
                lookups: habilis_network::protocol::LookupOpts::loopback(),
                password: false,
            }
            .encode()
        };
        let tickets = [ticket(0), ticket(1), ticket(2), ticket(3)];
        let mut listed_ads = 0_u32;
        Property::new(4096).check(|input| {
            let mut listings = TicketListings::default();
            let mut held = HashMap::new();
            for _ in 0..input.int_in_range(1_u8..=12)? {
                let ad = TicketAd {
                    ticket: input.choose(&tickets)?.clone(),
                    label: Some(habilis_network_property::unicode_text(input, 0..=80)?),
                };
                let body = serde_json::to_string(&ad).expect("an ad serializes");
                let text = property_input::near(input, &body)?;
                apply_all(&mut held, listings.note(&text, Instant::now()));
            }
            let snapshot = listings.snapshot().into_iter();
            let listed: HashMap<String, Option<String>> = snapshot
                .map(|listing| (listing.ticket, listing.label))
                .collect();
            listed_ads += u32::try_from(listed.len()).expect("4 tickets at most");
            assert_eq!(listed, held, "a reader of the events holds other listings");
            let mut labels = listed.values().flatten();
            let long = labels.any(|label| label.chars().count() > MAX_LABEL_CHARS);
            assert!(!long, "a label over the cap: {listed:?}");
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(listed_ads >= floor, "too few ads were listed: {listed_ads}");
    }
}
