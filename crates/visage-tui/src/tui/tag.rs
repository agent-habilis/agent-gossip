#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Div,
    Text,
    /// A `null`/`false` child: occupies zero rows, skipped by measure,
    /// arrange, and paint.
    Hole,
    /// Lines: out of the flow, as large as the content of the parent.
    Wires,
    Root,
}
