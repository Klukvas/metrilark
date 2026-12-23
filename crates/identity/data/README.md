# Embedded identity data

`passwords.bf16` is the complete production top-one-million **distinct NFKC**
password filter, not a small test fixture. Its 16-bit fingerprints occupy
2,261,131 bytes. It may reject additional passwords with an approximately
1/65,536 nominal false-positive probability. Zero-initialized unused
slots make queries whose fingerprint is zero more likely to be false positives
than they would be with randomized unused slots; all source members are still
required to match. Every source member was checked with
`xorf::Filter::contains` after construction; there are no false negatives.

`passwords-provenance.json` records the exact MIT-licensed SecLists revision,
unmodified consumed prefix checksum, physical-line and distinct-key counts,
normalization, key hash, deterministic construction seed and artifact SHA-256.
The first 1,000,003 physical lines of the ranked 10-million source are necessary:
the named million-password file contains duplicates. `SECLISTS-LICENSE` is the
upstream notice and is distributed with this derived artifact.

Reproduce offline after obtaining that pinned prefix (do not log corpus values):

```sh
cargo run --locked -p metrilark-identity --example build_password_filter -- \
  crates/identity/data/source-prefix.txt crates/identity/data
```

`source-prefix.txt` is ignored. The generator checks the source checksum and
counts before writing either output. Sorted hash keys, xorf 0.13.0's fixed
splitmix64 initial state of 1, zero-initialized unused fingerprint slots
(`default-features = false`, `binary-fuse` + `serde`), and explicit little-endian serialization produce
the same bytes. The runtime checks version, checksum, length and descriptor
bounds before accepting the embedded artifact or a configured replacement.
No runtime path contacts a password service.

Context policy compares the **whole** normalized password case-insensitively
against the full canonical email, its local part, and `metrilark`.
[NIST SP 800-63B-4 §3.1.1.2](https://pages.nist.gov/800-63-4/sp800-63b/authenticators/)
requires whole-password comparison rather than rejecting substrings.

`ua-regexes.json` is the Apache-2.0 uap-core `regexes.yaml` pinned in
`uap-provenance.json`, converted to JSON with no change to its content (the
provenance file records both checksums and the conversion). JSON avoids shipping
a YAML parser: `serde_yaml` is deprecated. `UAP-LICENSE` retains its license. The production parser is
ua-parser 0.2.2. Identity uses only browser-family and OS extractors, truncates
input to 512 UTF-8 bytes, drops versions, and persists only fixed coarse family
labels. Unknown captures map to `Unknown`; HbbTV maps to its static family so a
generic manufacturer capture cannot persist arbitrary input.
