# ADR 0004: Peer pairing over QUIC with pinned fingerprints

Status: Accepted

## Context

[PLAN.md §4.11](../../PLAN.md#411-peer-protocol-computer-to-computer) plans
Mac-to-Mac sync over QUIC (quinn + rustls). Each device holds an
Ed25519 key in the Keychain; the device ID is its certificate
fingerprint. Pairing shows a 6-digit code on both Macs, the user
confirms, and both sides pin each other's key, with one-click revoke
afterwards. Risk S9 in [PLAN.md §8](../../PLAN.md#8-risks-and-spikes)
asks whether that construction really delivers "no plaintext on the
wire; unpaired peers get nothing; one-click revoke" before P5 builds
on it. The fallback is TOFU with fingerprint confirmation.

Implementation update (2027-01-02): the same pairing now supports Linux
computers. Linux stores the Ed25519 identity in Secret Service and refuses
pairing when that credential store is unavailable. The Keychain statements
above describe the original macOS design.

## Question

Does QUIC (quinn) + rustls with self-signed device certificates, a
short authentication string (SAS) at pairing time and pinned
fingerprints afterwards give the security PLAN.md §4.11 promises?

## Method

The harness is a small Rust library plus tests and a bench binary in
`spikes/s9-peer-pairing/` (quinn 0.11, rustls 0.23 with the ring
provider, rcgen, sha2, tokio; versions pinned exactly).

- Identity: a fresh Ed25519 key in a self-signed certificate; the
  device ID is SHA-256 of the certificate DER.
- Verifier policy is an enum. `Pairing` accepts any peer certificate
  and records its fingerprint; `Pinned` accepts only fingerprints in a
  trust store and rejects everything else. Both sides always present a
  certificate (mutual TLS). The verifier reads the store at verify
  time, so removing a pin applies to the next handshake; a connection
  already open survives it.
- TLS is locked to version 1.3 and the suite list is filtered to the
  TLS 1.3 AEAD suites, so no TLS 1.2 or non-AEAD suite can be offered.
- SAS: six decimal digits from a commit-then-reveal exchange inside
  the TLS session. The dialer sends a hash commitment to a random
  nonce, the listener answers with its own nonce, the dialer reveals
  its nonce and the listener checks it against the commitment. The
  code hashes the TLS keying-material exporter output (RFC 5705, label
  `foldover-sas-v1`), both nonces and both device fingerprints, so it
  binds to this session and to the two identities.
- Why the commitment: an exporter-only code can be steered. A relay
  that is the TLS server on one leg picks its random after seeing the
  client's, so it can finish the other leg first and then retry
  candidate handshakes offline (about 500,000 signatures, seconds on a
  multicore machine) until both legs show the same six digits. With
  the commitment, each leg's code mixes a nonce the relay had not seen
  when it fixed its own input, as in Bluetooth numeric comparison.
- Tests: (1) honest pairing yields the same SAS on both sides and both
  pin each other; (2) a pinned reconnect carries data; (3) an unknown
  device is rejected in both directions; (4) a relay that terminates
  both legs with its own identity makes the two SAS codes differ; (5)
  removing a pin makes the next connection fail; (6) only TLS 1.3 AEAD
  suites are offered, the TLS 1.3 verification path ran on both ends,
  and exporter output is session-unique; (7) a dialer that reveals a
  nonce other than the one it committed to makes the listener abort.
- Bench: bytes/s for 1 GiB over loopback on one stream and on four
  parallel streams.

Run it with `spikes/s9-peer-pairing/run.sh results.json` (bash,
builds, runs `cargo test --release` and the bench, writes JSON) or
through the `spike-s9` workflow
([.github/workflows/spike-s9.yml](../../.github/workflows/spike-s9.yml)),
which appends the summary and JSON to the step summary and uploads the
JSON as an artifact. The workflow fails only on harness breakage; a
missed criterion is recorded, not thrown.

## Pass criteria

From PLAN.md §8 S9, made precise:

1. No plaintext: the only offered protocol is TLS 1.3, every suite is
   AEAD, and every connection is mutually authenticated (criteria 2
   and 3 exercise both verifier roles).
2. Unpaired peers get nothing: a peer whose fingerprint is not pinned
   cannot complete a handshake in either direction.
3. MITM detected: a relay terminating both legs shows two different
   6-digit codes, and it cannot steer them to match: a match is chance
   only, 1 in 1,000,000 per pairing attempt. The harness shows the
   difference for a relay that runs the exchange honestly (test 4) and
   that a relay revealing a different nonce is caught (test 7); that no
   strategy beats chance is argued in Method, not measured.
4. One-step revocation: removing a pin makes the very next connection
   attempt fail.
5. Throughput for 1 GiB loopback on one and four streams is recorded
   for later budgets; there is no threshold.

## Results

First CI run of spike-s9
([run 38951986555](https://github.com/L-K-M/Foldover/actions/runs/38951986555)),
GitHub `ubuntu-24.04` runner, release build.

| Metric | Result |
| --- | --- |
| honest_pairing_shows_matching_sas_and_pins | ok |
| pinned_reconnect_succeeds | ok |
| unknown_device_rejected_in_both_directions | ok |
| mitm_relay_makes_sas_differ | ok |
| revocation_breaks_next_connection | ok |
| negotiated_tls13_with_aead_cipher | ok |
| cheating_dialer_fails_commitment_check | ok |
| Bench 1 stream, 1 GiB loopback (MiB/s) | 455.0 |
| Bench 4 streams, 1 GiB loopback (MiB/s) | 528.9 |

The initial unknown-device test exercised the listener twice. The
corrected test covers both verifier roles and all seven tests pass
locally on Linux. Temporarily bypassing the client's pin check left
the old test green but made the corrected test fail; restoring the
check made it pass.

Criteria 1 to 4 pass within this harness. Loopback throughput does
not establish LAN performance.

## Decision

Accepted: P5 builds peer mode on quinn and rustls (ring), TLS 1.3
only, with self-signed Ed25519 device certificates, the certificate
fingerprint as device ID, and a trust store read at every handshake.
The six-digit pairing code comes from the commit-then-reveal exchange,
never from the exporter or the fingerprints alone. Revoking a device
also closes its open connections. The TOFU fallback is not needed.

## Driver implementation

`foldover-net::peer` ports the S9 transport into the workspace. Both TLS
roles require pinned certificates in `PeerMode::Paired`; an explicit
`PeerMode::Pairing` accepts an unpinned Ed25519 identity for code comparison.
Both modes require a client certificate, TLS 1.3 and ALPN
`foldover-peer-1`. Dialing checks the expected device ID in either mode.

The code uses the same commit-then-reveal construction. Its exporter and
hash labels are `foldover-pairing-code-v1` and
`foldover-pairing-commit-v1`. Each exchange uses a dedicated stream and
closes the connection on failure or after a 15-second deadline. Computing
a code never pins a device; the caller must obtain confirmation on both
devices. The pairing window and attempt limits belong to the future
pairing service.

The shared in-memory trust store tracks weak session handles. Revocation
removes the pin and closes that device's live channels, including clones
and open streams. Registration rechecks the pin under the same lock, so
a handshake finishing after revocation cannot publish a paired channel.
Stream handles retain their session even after all connection handles
are dropped. Other devices' channels remain open. Application frames use
a big-endian 32-bit byte length, bounded to 16 MiB on both reads and writes.
Buffers grow as payload arrives. Connections allow four bidirectional
streams and no unidirectional streams, bounding per-connection buffering.

Loopback tests cover code agreement, pinned reconnects, both certificate
verifier roles, missing client certificates, non-Ed25519 identities,
incorrect advertised IDs, false commitments, timeouts, session-specific
exporters, frame limits and truncation, and revocation of live channels.

### Persistent local identity

`foldover-endpoint::load_peer_identity` loads the local certificate and
Ed25519 private key from a generic-password item in the user's default
file Keychain. Its service is `ch.lkmc.foldover.peer-identity`, its account
is `local-device`, and synchronization is disabled. The existing Keychain
ACL and lock policy apply. File Keychains ignore per-query authentication-UI
flags, which the first native locked-store test exposed by hanging. The OS
driver serializes credential operations, temporarily disables Keychain UI
for its process, and restores the previous setting on completion or unwind.
Normal returns report restoration failures. Other Keychain access in this
process must use the same driver boundary.

The stored versioned binary record includes the original certificate DER
and PKCS#8 key. Keeping only the key and issuing another certificate would
change the device fingerprint. Restoration bounds the record to 16 KiB,
requires Ed25519, and checks that the certificate and private key match.
Temporary Rust record buffers are zeroized on drop.

Only a missing item permits creation. `SecItemAdd` never replaces an
existing item; the endpoint reads back and validates the winner before
returning an identity. Locked, denied, malformed or unavailable storage
fails explicitly, without generating a usable replacement. Other
platforms report unsupported storage. Keychain calls are blocking and
must run outside async runtime worker threads.

Tests cover exact fingerprint restoration, corrupt and mismatched records,
concurrent creators, read/write/read-back failures and pinned loopback
reconnects after reloading both identities. Native tests use temporary
Keychains to check reopen, exclusive creation, prompt-free locked-store
failure and preservation of an already-disabled interaction policy.
Installed-agent Keychain authorization across ad-hoc app updates remains
an integration gate.

Trust pins remain in memory. Discovery, persistent trust, folder
authorization, peer wire messages, the endpoint backend and pairing UI
remain P5 work. The agent does not load a peer identity or open a peer
listener yet.

## Consequences

- All criteria pass: PLAN.md §4.11 keeps quinn + rustls, the
  fingerprint device ID and pinned fingerprints as the P5 design, and
  states the SAS precisely: derived from the session and a
  commit-then-reveal nonce exchange, not from the fingerprints alone.
  Revoking a device also closes its open connections. The recorded
  throughput feeds the P5 transfer budget.
- Six digits are judged too weak even at chance level (1 in 1,000,000
  per attempt; repeated failed pairings should lock the window):
  lengthen the code in §4.11.
- Unpaired rejection or revocation fails: fall back to the §8 S9
  alternative, TOFU with fingerprint confirmation, and re-open the
  inbound policy ("ask, allow paired, allow list") before P5.
- Throughput is unusable for sync budgets: revisit §4.11 transport
  options (stream limits, congestion control, or a non-QUIC channel)
  before P5.
