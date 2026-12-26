# allmedia-signed

One envelope for signed files: what kind of file it is, its serial number, who
signed it and the payload, all in one file, under an ed25519 signature. For
things an app fetches from a place it does not have to trust: patch files,
update manifests, extractor scripts.

No I/O: bytes in, a payload or a refusal out. The only dependency is `ring`.

```rust
let keys = ["d75a98…511a".parse::<PublicKey>()?];
let file = verify(&bytes, Kind::Patches, &keys, newest_serial_seen)?;
use_it(file.serial(), file.payload());
```

## What `verify` promises

- The payload is, byte for byte, what the owner of one of `keys` signed, as
  this kind of file and under this serial number. It is never parsed or written
  anew before the check.
- Nothing of the payload is given out or looked at when anything is wrong.
- An old file is refused, if the caller remembers the highest serial number it
  has seen and passes it on. The crate remembers nothing itself.
- Without a key everything is refused. Do not use a made-up key until there is
  a real one, but no key.

Each refusal is a case of its own in `Refusal`. The kind and the serial number
are compared after the signature was found right, so `WrongKind` and
`OldSerial` are always about a genuine file.

What it can't tell: whether there is a newer file that somebody keeps from the
app. Nothing in the file says until when it is good.

## The bytes

Numbers are big-endian.

| Offset | Length | Field |
|---|---|---|
| 0 | 16 | `allmedia-signed` in ASCII and a zero byte |
| 16 | 1 | version of this layout: 1 |
| 17 | 1 | length of the kind, `k` |
| 18 | `k` | the kind in ASCII: `patches`, `update` or `scripts` |
| 18 + `k` | 8 | serial number |
| 26 + `k` | 8 | key id: the first 8 bytes of the SHA-256 of the public key's 32 bytes |
| 34 + `k` | 4 | length of the payload, `n` |
| 38 + `k` | `n` | the payload |
| 38 + `k` + `n` | 64 | ed25519 signature (RFC 8032, pure) of all bytes before it |

The file ends there, and one byte more is a refusal. All in all it is at most
256 KiB (`MAX_LEN`).

- The signature covers the first 16 bytes too. They are the fixed string that
  keeps a signature made for something else from being used here.
- The two fields that vary in length have it in front, so no byte can move from
  one field into the next.
- The key id only picks the key to check with. If it is wrong, the check fails.
- A change to this layout gets a new version number. Apps refuse versions they
  don't know.

## Several keys

To replace a key: ship an app that has the old public key and the new one, sign
with the new key once enough people have that app, then ship one without the
old key.

## The feature `sign`

Off by default. It adds `SigningKey`, which makes keys (PKCS#8, not encrypted)
and signs. The tool `apps/allmedia-sign` in this repository uses it. An app
that only checks files does not need it.
