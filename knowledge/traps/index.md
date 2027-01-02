# Trap

* [A test run in a background subshell ignores SIGINT](background-test-runs-ignore-sigint.md) - A script that starts tests with `( … ) \&` makes its children inherit an ignored SIGINT, so a test that stops a node with SIGINT can hang.
