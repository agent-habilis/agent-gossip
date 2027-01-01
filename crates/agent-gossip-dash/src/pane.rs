use std::fmt;

use uuid::Uuid;

const PREFIX: &str = "block:";
/// The characters of a UUID with its hyphens, the one form that rex writes.
const ID_LENGTH: usize = 36;

/// A pane of rex, by the id of its block. Another peer says it, so it holds a parsed id and no
/// text: what goes to rex is written from the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pane(Uuid);

impl Pane {
    /// The pane that `text` names, when all of it is the id of a block.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let id = text
            .strip_prefix(PREFIX)
            .filter(|id| id.len() == ID_LENGTH)?;
        Uuid::try_parse(id).ok().map(Self)
    }
}

impl fmt::Display for Pane {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{PREFIX}{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use crate::pane::Pane;

    const ID: &str = "block:01a2c9f8-f045-7d56-b5e6-2755cb699f10";

    #[test]
    fn the_id_of_a_block_reads_back_as_it_was() {
        let pane = Pane::parse(ID).expect("the form that rex writes");
        assert_eq!(pane.to_string(), ID, "rex gets what it wrote");
    }

    #[test]
    fn a_text_that_is_more_or_other_than_the_id_of_a_block_is_no_pane() {
        let long = format!("{ID}{}", "0".repeat(1 << 16));
        for text in [
            "",
            "block:",
            "window:01a2c9f8-f045-7d56-b5e6-2755cb699f10",
            "01a2c9f8-f045-7d56-b5e6-2755cb699f10",
            "block:01a2c9f8f0457d56b5e62755cb699f10",
            "block:{01a2c9f8-f045-7d56-b5e6-2755cb699f10}",
            "block:01a2c9f8-f045-7d56-b5e6-2755cb699f10 extra",
            "block:01a2c9f8-f045-7d56-b5e6-2755cb699f10\n",
            "block:01a2c9f8-f045-7d56-b5e6\n2755cb699f10",
            " block:01a2c9f8-f045-7d56-b5e6-2755cb699f10",
            "--server=x",
            "block:--server=x",
            "block:01a2c9f8-f045-7d56-b5e6-2755cb699f1;",
            long.as_str(),
        ] {
            assert_eq!(Pane::parse(text), None, "it starts {:?}", text.get(..60));
        }
    }
}
