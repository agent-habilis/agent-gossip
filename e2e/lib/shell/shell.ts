// POSIX single-quote: the result is one literal word for sh.
export function q(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}
