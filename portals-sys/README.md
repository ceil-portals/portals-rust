# portals-sys

The portals core in C, built into the crate, and the plain functions over it. The crate [`portals`](https://crates.io/crates/portals) is them made safe: a program takes that one, and needs nothing of this one.

The build compiles the core's files with the limits the crate fixes: 32 names, 64 connections, and frames and queues of 65,535 bytes. A program that uses the crate cannot change them. It needs a C compiler beside cargo.

The core is [the portals library in C](https://github.com/ceil-portals/portals-c). The crate lives in [the repository of portals in Rust](https://github.com/ceil-portals/portals-rust), whose README says the rest.

## Licence

MIT, in [LICENSE](LICENSE).

The licence does not give the name CEIL Portals, a trademark of ceil.dev. [The paradigm's `TRADEMARK.md`](https://github.com/ceil-portals/portals-paradigm/blob/main/TRADEMARK.md) says when a program may say it complies with CEIL Portals.
