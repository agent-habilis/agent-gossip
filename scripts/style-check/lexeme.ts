// The lexemes in which a `//`, a `/*` or a `"` is not what it looks like: a raw string, a string, a
// char literal (`'"'`), then the two comment forms. Matched in this order, left to right, so a `//`
// inside a string stays text and a quote inside a raw string does not end it.
export const LEXEME = /b?r(#*)"[\s\S]*?"\1|b?"(?:[^"\\]|\\[\s\S])*"|'(?:[^'\\\n]|\\.[^'\n]*)'|\/\*[\s\S]*?\*\/|\/\/[^\n]*/g;
