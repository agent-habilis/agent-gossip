#!/usr/bin/env bun
// Fails when the release build depends on `arbitrary`, which makes values for tests only.

/** The package and features of each release build: `cargo task release` and `release.yml`. */
const RELEASE = ["--package", "agent-gossip"];

const argv = [
  "cargo", "tree", "--locked", ...RELEASE, ...Bun.argv.slice(2),
  "--edges", "normal", "--target", "all", "--invert", "arbitrary", "--prefix", "none",
];
const tree = Bun.spawnSync(argv, { cwd: `${import.meta.dir}/../..` });
if (tree.exitCode !== 0) {
  console.error(tree.stderr.toString());
  process.exit(tree.exitCode);
}
const found = tree.stdout.toString().trim();
if (found !== "") {
  console.error(`The release build gets \`arbitrary\`:\n${found}`);
  process.exit(1);
}
