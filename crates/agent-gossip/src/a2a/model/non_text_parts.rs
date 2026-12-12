use super::Message;

/// An A2A [`Message`] with its text parts taken out, and the size of its JSON.
///
/// A task leg event keeps the joined text beside the message. Keeping the text
/// parts too would hold every brief twice, and the surfaced ring charges what
/// an event holds against its byte cap, so the size is taken once, here.
#[derive(Debug, Clone)]
pub struct NonTextParts {
    message: Message,
    bytes: usize,
}

impl NonTextParts {
    pub(crate) fn of(mut message: Message) -> Self {
        message.parts.retain(|part| part.text.is_none());
        let bytes = serde_json::to_string(&message).map_or(0, |text| text.len());
        Self { message, bytes }
    }

    /// The message, with no text part left.
    #[must_use]
    pub fn message(&self) -> &Message {
        &self.message
    }

    /// The bytes of the message as JSON.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::NonTextParts;
    use crate::a2a::{Message, Part, Role};

    #[test]
    fn the_text_parts_leave_and_the_size_counts_the_rest() {
        let mut message = Message::text(Role::User, &"t".repeat(4096));
        message.parts.push(Part {
            raw: Some("r".repeat(8192)),
            ..Part::default()
        });
        let parts = NonTextParts::of(message);
        assert!(
            parts.message().parts.iter().all(|part| part.text.is_none()),
            "the joined text of the event already holds the text"
        );
        assert!(
            (8192..8192 + 512).contains(&parts.bytes()),
            "the raw part is charged and the text is not: {}",
            parts.bytes()
        );
    }
}
