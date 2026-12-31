use std::ops::RangeInclusive;

use habilis_network::protocol::ShardGroup;
use habilis_network::protocol::reassembly::RepairTicket;
use habilis_network::util::consts::{
    MAX_SHARD_TOTAL, REASSEMBLY_ASK_MAX_RANGES, REASSEMBLY_ASK_MAX_SHARDS,
};
use habilis_network::util::js_number::JsUint;
use serde::{Deserialize, Serialize};

/// What a receiver of a split body tells its author with `shard/repair`: the shards that it
/// lacks, or that it has them all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShardAsk {
    pub(crate) group: ShardGroup,
    pub(crate) held: u32,
    pub(crate) total: u32,
    pub(crate) missing: Vec<RangeInclusive<u32>>,
}

/// The `params` of the ask.
#[derive(Serialize, Deserialize)]
struct Params {
    group: String,
    held: JsUint,
    total: JsUint,
    missing: Vec<[JsUint; 2]>,
}

impl ShardAsk {
    pub(crate) fn is_complete(&self) -> bool {
        self.held == self.total
    }

    pub(crate) fn of(ticket: &RepairTicket) -> Self {
        Self {
            group: ticket.group.clone(),
            held: ticket.held,
            total: ticket.total,
            missing: ticket.missing.clone(),
        }
    }

    pub(crate) fn to_params(&self) -> serde_json::Value {
        let number = |value: u32| JsUint::saturating(u64::from(value));
        let ranges = self.missing.iter();
        let missing = ranges
            .map(|range| [number(*range.start()), number(*range.end())])
            .collect();
        serde_json::json!(Params {
            group: self.group.as_str().to_owned(),
            held: number(self.held),
            total: number(self.total),
            missing,
        })
    }

    /// `None` for an ask that no receiver makes: a peer sets how much this node sends with it.
    pub(crate) fn parse(params: &serde_json::Value) -> Option<Self> {
        let params = Params::deserialize(params).ok()?;
        let number = |value: JsUint| u32::try_from(value.get()).ok();
        let total = number(params.total).filter(|total| (1..=MAX_SHARD_TOTAL).contains(total))?;
        let held = number(params.held).filter(|held| *held <= total)?;
        if params.missing.len() > REASSEMBLY_ASK_MAX_RANGES
            || params.missing.is_empty() != (held == total)
        {
            return None;
        }
        let mut missing = Vec::with_capacity(params.missing.len());
        let mut lowest = 0;
        let mut named = 0;
        for [from, to] in params.missing {
            let (from, to) = (number(from)?, number(to)?);
            if from < lowest || from > to || to >= total {
                return None;
            }
            lowest = to + 1;
            named += to - from + 1;
            missing.push(from..=to);
        }
        (named <= REASSEMBLY_ASK_MAX_SHARDS).then_some(Self {
            group: ShardGroup::parse_uuid(&params.group)?,
            held,
            total,
            missing,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::ShardAsk;

    const GROUP: &str = "550e8400-e29b-41d4-a716-446655440000";

    fn parse(held: u64, total: u64, missing: &serde_json::Value) -> Option<ShardAsk> {
        ShardAsk::parse(&json!({
            "group": GROUP, "held": held, "total": total, "missing": missing,
        }))
    }

    #[test]
    fn an_ask_reads_back_as_it_was_written() {
        let ask = parse(7, 10, &json!([[0, 1], [9, 9]])).expect("2 ranges of a group of 10");

        assert_eq!(ask.missing, [0..=1, 9..=9], "both ends are part of a range");
        assert!(!ask.is_complete(), "3 shards are still to come");
        let written = ask.to_params();
        assert_eq!(
            ShardAsk::parse(&written),
            Some(ask),
            "the author reads {written}"
        );
    }

    #[test]
    fn all_held_and_nothing_missing_is_complete() {
        let ask = parse(10, 10, &json!([])).expect("a receiver with every shard names none");

        assert!(ask.is_complete(), "the author hears that it arrived");
    }

    #[test]
    fn an_ask_that_no_receiver_makes_is_refused() {
        let one_range_too_many: Vec<[u32; 2]> = (0..65).map(|index| [index * 2; 2]).collect();
        let refused = [
            (0, 0, json!([])),
            (0, 65_537, json!([[0, 0]])),
            (11, 10, json!([])),
            (9, 10, json!([])),
            (10, 10, json!([[0, 0]])),
            (0, 10, json!([[0, 10]])),
            (0, 10, json!([[2, 1]])),
            (0, 10, json!([[3, 4], [0, 1]])),
            (0, 10, json!([[0, 3], [3, 4]])),
            (0, 300, json!([[0, 256]])),
            (0, 200, json!(one_range_too_many)),
        ];
        for (held, total, missing) in refused {
            assert_eq!(
                parse(held, total, &missing),
                None,
                "a receiver never says held {held} of {total}, missing {missing}"
            );
        }
        assert_eq!(
            ShardAsk::parse(&json!({"group": GROUP, "missing": [0, 3]})),
            None,
            "a list of single indexes"
        );
    }
}
