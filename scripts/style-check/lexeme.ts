// The lexemes in which a `//`, a `/*` or a `"` is not what it looks like: a raw string, a string, a
// char literal (`'"'`), then the two comment forms. Matched in this order, left to right, so a `//`
// inside a string stays text and a quote inside a raw string does not end it.
const LEXEME = /b?r(#*)"[\s\S]*?"\1|b?"(?:[^"\\]|\\[\s\S])*"|'(?:[^'\\\n]|\\.[^'\n]*)'|\/\*|\/\/[^\n]*/g;

/** The end of the block comment that opens at `open`. Rust nests them, which no regex can count. */
function blockCommentEnd(text: string, open: number): number {
  let depth = 0;
  for (const mark of text.slice(open).matchAll(/\/\*|\*\//g)) {
    depth += mark[0] === "/*" ? 1 : -1;
    if (depth === 0) return open + mark.index + 2;
  }
  return text.length;
}

/** `text` with each lexeme, a whole nested block comment included, changed by `replace`. */
export function replaceLexemes(text: string, replace: (lexeme: string) => string): string {
  const next = new RegExp(LEXEME);
  let out = "";
  let at = 0;
  for (let found = next.exec(text); found !== null; found = next.exec(text)) {
    // A quote inside a comment opens no string, so the scan goes on after the comment.
    if (found[0] === "/*") next.lastIndex = blockCommentEnd(text, found.index);
    out += text.slice(at, found.index) + replace(text.slice(found.index, next.lastIndex));
    at = next.lastIndex;
  }
  return out + text.slice(at);
}
