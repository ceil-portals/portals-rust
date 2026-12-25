# portals-sys

The portals core in C, compiled into the crate, and raw FFI bindings to it. The [`portals`](https://crates.io/crates/portals) crate is the safe wrapper around them: add that crate to your project, and you never need to use this one directly.

The build compiles the source files of the core and of its JSON packager with the limits that the crate sets: 32 names, 64 connections, frames of 65,510 bytes, queues of 65,535 bytes, and 256 levels of lists and maps in a value that the packager converts. You cannot change them. Building it requires a C compiler alongside cargo.

The core is [the portals library in C](https://github.com/ceil-portals/portals-c). The crate is developed in [the repository of portals in Rust](https://github.com/ceil-portals/portals-rust), whose README documents the rest.

## Licence

MIT, see [LICENSE](LICENSE).

The licence does not grant the right to use the name CEIL Portals, a trademark of ceil.dev. [The paradigm's `TRADEMARK.md`](https://github.com/ceil-portals/portals-paradigm/blob/main/TRADEMARK.md) explains when a program may state that it complies with CEIL Portals.
