# portals-e2ee

End-to-end encryption for an ether whose frames pass through a relay. Two sides that use this crate encrypt every frame between themselves: the relay, and anyone who controls it, cannot read a frame, change one, or forge one. The crate does no input or output. Your ether passes it every frame that the core sends and every payload that arrives, and carries out what it returns.

This implementation has not had an independent security audit.

## Installation

```toml
[dependencies]
portals-e2ee = "0.2.0-beta.1"
```

It requires Rust 1.95 or later, and a C compiler alongside cargo. It does not depend on the `portals` crate.

## Example

Both sides run in one process here, and a loop replaces the relay:

```rust
use std::collections::VecDeque;

use portals_e2ee::{Output, RemoteSide, Sessions};

fn main() {
    // In your application, a private key is 32 random bytes that it stores.
    let mut alice = Sessions::new(&[1; 32]);
    let mut bob = Sessions::new(&[2; 32]);
    let to_bob = RemoteSide { address: "bob".into(), key: bob.key() };

    // There is no session yet, so the frame is dropped and a handshake starts.
    let mut waiting = VecDeque::from([("alice", alice.send(&to_bob, b"hello"))]);
    while let Some((name, outputs)) = waiting.pop_front() {
        for output in outputs {
            match output {
                Output::Payload { address, payload } if address == "bob" => {
                    waiting.push_back(("bob", bob.arrive(name, &payload)));
                }
                Output::Payload { payload, .. } => {
                    waiting.push_back(("alice", alice.arrive(name, &payload)));
                }
                // A session has begun: alice's core sends its frame again.
                Output::State { to } if to == to_bob => {
                    waiting.push_back(("alice", alice.send(&to, b"hello")));
                }
                // The core of bob has nothing to send.
                Output::State { .. } => {}
                Output::Frame { from, frame } => {
                    let text = String::from_utf8_lossy(&frame);
                    println!("{name} received {text} from {}", from.address);
                }
            }
        }
    }
}
```

It prints `bob received hello from alice`.

## Keys

Each side has an X25519 key pair. Its private key is 32 random bytes from a cryptographically secure source, and its public key identifies it to other sides. A link to a side carries the text of its public key: 43 characters, in base64url without padding.

| Function | Description |
| --- | --- |
| `write_key(key)` | Returns the text of a public key |
| `read_key(text)` | Returns the public key of a text, or `None` if the text is not valid. Each key has exactly one valid text |

A *remote side* is another side as this side reaches it through the relay: `RemoteSide { address, key }`. The relay reports the address, so only the key identifies a remote side. Several remote sides can have the same address.

## Sessions

Create one `Sessions` for each side that your program runs:

| Call | Description |
| --- | --- |
| `Sessions::new(private)` | Creates the sessions of the side with this private key |
| `.clock(closure)` | Optional. The closure returns the time in milliseconds, and must also count while the device sleeps. Default: the system's clock |
| `.max_data_messages(limit)` | Optional. The number of data messages after which a session sends no more. Default: 2^32. It can only be lowered: the call panics for 0 and for a number above 2^32 |
| `.ephemeral(closure)` | Optional, for tests. The closure returns the 32 bytes of a new ephemeral private key. Default: random bytes from the operating system |
| `key()` | Returns the public key of this side |
| `send(to, frame)` | Handles a frame that the core sends to a remote side, and returns the outputs |
| `arrive(address, payload)` | Handles a payload that arrived from an address, and returns the outputs |

Call `send` and `arrive` in the order in which frames and payloads occur, and carry out the outputs of each call in order:

| `Output` | What to do |
| --- | --- |
| `Payload { address, payload }` | Send the payload to the address |
| `Frame { from, frame }` | Pass the frame to the core. The holder of `from.key` sent it |
| `State { to }` | Request that the core sends its state to this remote side: for each connection, everything that is not acknowledged. A session with the remote side has begun, and earlier frames may have been dropped. An ether of a `Portal` returns `Arrived::Resend` with the remote side's link from `poll`, and the portal then resends immediately instead of at its next resend interval |

`send` and `arrive` panic if the operating system returns no random bytes.

## How it works

Two sides share a session: two keys, one for each direction. A frame that is sent without a session is dropped, and starts a handshake of two payloads. The core resends the frame, like any frame that is not acknowledged.

The handshake is `Noise_IK_25519_AESGCM_SHA256` of the [Noise Protocol Framework](https://noiseprotocol.org/noise.html), with the prologue `portals-relay-e2ee/1`. Every handshake derives new keys. If a private key is stolen, a recording of earlier payloads shows which public keys started a handshake with its owner, but it does not show a frame. Every payload starts with a type byte:

| Type | Name | Size | Content |
| --- | --- | --- | --- |
| 1 | Initiation | 97 bytes | The first message of the handshake |
| 2 | Response | 49 bytes | The second message of the handshake |
| 3 | Data message | The frame and 25 bytes | An 8-byte counter, and the frame, encrypted with AES-256-GCM |
| 4 | No session | 1 byte | Sent for a data message that cannot be decrypted under any session, such as after a restart. The other side then starts a new handshake with its next frame |

A session is confirmed once the remote side has proved that it holds its private key: with the response, or with the first data message after it. Until then the session is unconfirmed: nothing is sent under it, and it is not reported to you.

A changed payload is dropped. A data message is also dropped if it arrives twice, or if its counter is 64 or more below the highest one that arrived, even if it never arrived before.

## The limits

They are fixed, except the last one, which `.max_data_messages(limit)` can lower:

| Limit | Value |
| --- | --- |
| The largest frame that is sent. A larger one is dropped | 65,510 bytes |
| Remote sides held at the same time. One more replaces the one used longest ago | 256 |
| Remote sides held at the same time at one address. One more replaces the one used longest ago at that address | 4 |
| Unconfirmed sessions held at the same time, at most one for each address. One more replaces the oldest | 64 |
| How long an unconfirmed session is held | 30 seconds |
| How long an initiation waits for its response | 30 seconds |
| The shortest time between two initiations to one remote side | 1 second |
| The shortest time between two "no session" payloads to one address | 1 second |
| Addresses that a "no session" payload is sent to within 1 second | 64 |
| How long this side sends frames to a silent remote side before it starts a new handshake | 5 seconds |
| The age of a session after which a new handshake starts | 1 hour |
| The age of a session after which it is forgotten | 2 hours |
| Data messages that one session sends, including the empty one that confirms it. After them, the next frame is dropped and a new handshake starts | 2^32 |

## Notes

- Resend unacknowledged frames at least once a second, as a portal does. While the frames to a remote side are 5 seconds or more apart, its silence is not detected.
- Call `send` when your ether can send the payload. An ether that keeps only the newest frame of a connection while it waits must do so before it calls `send`, because a payload cannot be read.
- If your ether reports a remote side as a number, such as `who` in the `portals` crate, assign the numbers in sequence from 1. Do not compute a number from the key: two keys can have the same one.
- `Sessions` has no thread and no timer, and can move to another thread.
- A session or a handshake that is past its time (see [The limits](#the-limits)) is removed at the next call of `send` or `arrive`, for any remote side. Until then its keys stay in memory. To remove it on time, call `arrive` on a timer with an empty payload, from any address: `sessions.arrive("", &[])` removes everything that is past its time, and returns no output.
- To end all sessions, drop the `Sessions`. Nothing is sent. The private key and the keys of unfinished handshakes are overwritten in memory. The keys of the sessions are objects of `ring`, which does not overwrite them.

## Limitations

- A link must reach the other person unchanged. Whoever can change it can replace the key in it.
- A side that enters a link reaches the holder of the key in that link. The side that is entered knows only that every frame comes from the holder of the same key: anyone who has the link can enter with a key that they created. Your application decides what a remote side may do.
- The relay still sees which address sends to which, when, and how many bytes. It can drop, delay and repeat payloads.
- The crate does not create or store the private key, does not read links, and does not send anything: your application and your ether do.
- Sessions are held in memory only. After a restart, new handshakes follow.
- A frame of more than 65,510 bytes is dropped each time it is sent, so the calls and replies in it never arrive. A core of the `portals` crate builds no larger frame.
- A frame of zero bytes is encrypted and sent, but the other side never returns it as a `Frame`.

## Testing

```sh
cargo test -p portals-e2ee
```

The tests read the test cases from the folder [`e2ee-vectors`](https://github.com/ceil-portals/e2ee-vectors) beside this repository, or from the folder set in the environment variable `E2EE_VECTORS`. To also check the handshake against the published test vectors of Noise, set `NOISE_VECTORS` to the path of `cacophony.txt`. If it is not set, that test prints that it is skipped.

## Licence

MIT, see [LICENSE](LICENSE).

The licence does not grant the right to use the name CEIL Portals, a trademark of ceil.dev. [The paradigm's `TRADEMARK.md`](https://github.com/ceil-portals/portals-paradigm/blob/main/TRADEMARK.md) explains when a program may state that it complies with CEIL Portals.
