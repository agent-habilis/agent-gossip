use agent_gossip_topology::topology::Place;
use habilis_network::protocol::{LookupOpts, RelayChoice};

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
    use habilis_network::protocol::{LookupOpts, RelayChoice};

    use super::visibility;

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
    }
}
