# Driving core tests

The sibling unit tests exercise request validation, command reconciliation, approval and create retries, session metadata and detach. The Hegel campaign interleaves these operations against an independent model and checks the complete state after every event.

`integration/main.rs` exercises the public backend port and budget runner with a manually advanced shared clock. The backend is a test double. These tests cover client deadlines and recovery, without opening a gateway or measuring a real transport.
