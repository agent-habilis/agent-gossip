use agent_gossip_topology::topology::Place;
use habilis_network::protocol::{LockedMesh, LookupOpts, MeshId, RelayChoice};

/// The place of this word, as a daemon or a peer writes it.
pub(crate) fn place_named(word: &str) -> Option<Place> {
    let places = [Place::Local, Place::Network, Place::Internet];
    let mut places = places.into_iter();
    places.find(|place| place.label() == word)
}

/// The visibility that the id of a gossip carries, with a password or without.
pub(crate) fn of_id(id: &MeshId) -> Option<Place> {
    let mesh: LockedMesh = id.as_str().parse().ok()?;
    Some(visibility(&mesh.config().lookups))
}

/// How far a gossip with these lookups can be found: the widest of them counts.
pub(crate) fn visibility(lookups: &LookupOpts) -> Place {
    if lookups.dht || !matches!(lookups.relay_lookup, RelayChoice::Disabled) {
        Place::Internet
    } else if lookups.mdns {
        Place::Network
    } else {
        Place::Local
    }
}

#[cfg(test)]
mod tests {
    use agent_gossip_topology::topology::Place;
    use habilis_network::protocol::{LookupOpts, MeshId, RelayChoice};

    use super::{of_id, visibility};

    #[test]
    fn the_widest_lookup_gives_the_visibility() {
        let custom = || RelayChoice::Custom(Vec::new());
        let cases = [
            (false, false, RelayChoice::Disabled, Place::Local),
            (true, false, RelayChoice::Disabled, Place::Network),
            (false, true, RelayChoice::Disabled, Place::Internet),
            (true, true, RelayChoice::Disabled, Place::Internet),
            (false, false, RelayChoice::Pinned, Place::Internet),
            (true, false, RelayChoice::Pinned, Place::Internet),
            (false, true, RelayChoice::Pinned, Place::Internet),
            (true, true, RelayChoice::Pinned, Place::Internet),
            (false, false, custom(), Place::Internet),
            (true, false, custom(), Place::Internet),
        ];
        for (mdns, dht, relay, wanted) in cases {
            let mut lookups = LookupOpts::loopback();
            (lookups.mdns, lookups.dht, lookups.relay_lookup) = (mdns, dht, relay);
            assert_eq!(visibility(&lookups), wanted, "{lookups:?}");
        }
    }

    #[test]
    fn each_preset_and_a_topic_gossip_have_their_visibility() {
        assert_eq!(
            visibility(&LookupOpts::loopback()),
            Place::Local,
            "nothing leaves the machine"
        );
        assert_eq!(
            visibility(&LookupOpts::public_preset()),
            Place::Internet,
            "anyone can look it up"
        );
        let topic = crate::topic::derive_topic_mesh("standup").expect("the test topic is valid");
        assert_eq!(
            visibility(topic.lookups()),
            Place::Internet,
            "strangers meet by the string"
        );
        let id: MeshId = topic.to_string().parse().expect("a mesh writes its own id");
        assert_eq!(of_id(&id), Some(Place::Internet), "the id says it too");
    }
}
