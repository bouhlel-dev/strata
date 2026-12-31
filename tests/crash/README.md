# Crash / fault-injection harness (milestone 1)

This folder hosts crash-safety harnesses. Milestone 1 provides the `faultfs`
layer and storage-level tests that simulate torn writes and injected I/O errors.

Run:

```bash
cargo test -p storage
```

Upcoming milestones add WAL/ARIES recovery and a randomized kill-point harness
that verifies committed-vs-uncommitted visibility across crashes.