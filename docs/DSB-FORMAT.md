# DSB archive format, version 1.0

DSB ("Dewako Secure Backup") is the archive format of the Dewako Storage Suite's backups (formerly Dewako Storage Tool).
This document is the specification; `app/src-tauri/src/backup/format.rs` and
`archive.rs` are the implementation. All integers are little-endian. Hashes are BLAKE3.

## Design goals

- **Damage is found, not followed.** Every record carries a checksum of its own header
  and a hash of its payload, so damage is detected even without the password; a
  trailer commits to every record header.
- **Tampering is found when encrypted.** Every record is sealed with XChaCha20-Poly1305
  under associated data naming the archive, the record's kind and its sequence
  number, so records cannot be altered, swapped, reordered or moved between archives.
  The header and trailer carry a keyed BLAKE3 MAC.
- **Hostile input is safe.** Every length is checked against a fixed limit before
  anything is allocated or read (`format::max_payload`); the fuzz test
  `malformed_archives_never_crash` feeds truncated, bit-flipped and random archives.
- **Interrupted writes are obvious.** An archive without a valid trailer is
  "incomplete" and is never offered for restore. While being written its files end in
  `.unverified` (earlier versions used `.partial`, which is still read). The trailer is
  written, synced and the files given their final names, the first part last, only after
  the verification chosen for the backup has passed. A stop between those renames leaves
  some later parts with their final names; a reader of the unfinished archive accepts them
  if their part header names this archive.
- **A verification result is not part of the archive.** It is kept beside it in
  `NAME.dsb.verify` (JSON), which names the archive by identifier, header hash and trailer
  hash. Restoring to a disk needs a record that every chunk passed
  ([BACKUP.md](BACKUP.md#which-archives-can-be-restored)). `NAME.dsb.verify.failed` beside
  it says the archive once did not open, and `NAME.dsb.verify.lock` exists only while a
  check or restore holds the record. Readers that do not know these files ignore them; the
  archive's bytes and version are unchanged.
- **Versioned.** A reader refuses a different major version and any unknown bit of
  `required`; it ignores unknown bits of `optional`.

## Logical stream

An archive is one logical byte stream:

```text
Header | Record(manifest) | Record(chunk) … | Record(index) | Record(results) | Trailer
```

### Split archives

With splitting, the stream is cut into parts of `split` bytes. Part 1 is `NAME.dsb`;
part *n* > 1 is `NAME.dsb.00n` (`.002`, `.003`, …). Parts after the first begin with a
64-byte part header before their share of the stream:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `DSBPART1` |
| 8 | 16 | archive id |
| 24 | 4 | part number (1-based) |
| 28 | 4 | reserved, 0 |
| 32 | 8 | logical start of this part's data = (number − 1) × split |
| 40 | 20 | reserved, 0 |
| 60 | 4 | CRC-32 of bytes 0..60 |

A reader finds the parts by name, checks every part header (id, number, logical start,
CRC) and reports missing or foreign parts by number.

## Header

Fixed part (80 bytes):

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | magic `89 44 53 42 0D 0A 1A 0A` (`\x89DSB\r\n\x1a\n`) |
| 8 | 2 | major version (1) |
| 10 | 2 | minor version (0) |
| 12 | 4 | header length in bytes |
| 16 | 8 | `required` feature bits: 1 = encrypted, 2 = split |
| 24 | 8 | `optional` feature bits: 1 = recovery-key slot present |
| 32 | 16 | archive id (random) |
| 48 | 8 | created, seconds since 1970 |
| 56 | 8 | split: bytes of stream per part, 0 = one file |
| 64 | 4 | chunk size (largest chunk of original data; at most 64 MiB) |
| 68 | 1 | cipher: 0 none, 1 XChaCha20-Poly1305 |
| 69 | 1 | KDF: 0 none, 1 Argon2id |
| 70 | 1 | number of key slots (at most 4) |
| 71 | 1 | reserved |
| 72 | 4 | length of the public metadata (at most 64 KiB) |
| 76 | 4 | reserved |

Then one 128-byte **key slot** per slot:

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | kind: 1 password, 2 recovery key |
| 1 | 3 | reserved |
| 4 | 4 | Argon2id memory, KiB (262144 = 256 MiB) |
| 8 | 4 | Argon2id passes (3) |
| 12 | 4 | Argon2id lanes (4) |
| 16 | 32 | salt |
| 48 | 72 | wrapped data key: 24-byte nonce ‖ sealed 32-byte key ‖ 16-byte tag |
| 120 | 8 | zero padding |

Then the **public metadata** (UTF-8 JSON, never secret: tool version, creation time,
whether the archive is encrypted), then a 32-byte BLAKE3 hash of everything before it,
then a 32-byte MAC (keyed BLAKE3 of everything before the MAC under the archive's MAC
key; zeros when not encrypted).

## Keys

- The data key (DEK) is 32 random bytes.
- Password slot: KEK = Argon2id(password, salt, m = 256 MiB, t = 3, p = 4), 32 bytes.
- Recovery-key slot: the recovery key is 32 random bytes shown to the user as 56
  base-32 characters (with a 3-byte check, grouped by dashes); KEK =
  BLAKE3-derive-key("Dewako DSB v1 recovery key slot", recovery key).
- Each slot wraps the DEK with XChaCha20-Poly1305 under its KEK, with associated data
  archive id ‖ slot kind.
- Record key = BLAKE3-derive-key("Dewako DSB v1 record encryption", DEK).
- MAC key = BLAKE3-derive-key("Dewako DSB v1 archive authentication", DEK).
- Keys and passwords are kept in zeroizing buffers and never written to logs or
  journals.

## Records

Each record is a 40-byte header and a payload:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | `DSBR` |
| 4 | 1 | kind: 1 manifest, 2 chunk, 3 index, 4 results |
| 5 | 1 | flags: 1 = sealed |
| 6 | 2 | reserved |
| 8 | 8 | sequence number (0, 1, 2, … in stream order) |
| 16 | 4 | payload length |
| 20 | 16 | first 16 bytes of BLAKE3(payload as stored) |
| 36 | 4 | CRC-32 of bytes 0..36 |

A sealed payload is 24-byte nonce ‖ ciphertext ‖ 16-byte tag, sealed under the record
key with associated data archive id (16) ‖ kind (1) ‖ sequence number (8).

Payload limits: chunk ≤ 64 MiB + overhead; manifest and results ≤ 64 MiB; index ≤ 1 GiB.

### Chunk payload (before sealing)

A 56-byte **prelude**, then the stored data:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | disk byte offset of the data (file archives: the file's number) |
| 8 | 8 | offset inside the file (file archives; 0 for disk data) |
| 16 | 4 | length of the original data |
| 20 | 1 | encoding: 0 raw, 1 LZ4, 2 Zstandard, 3 all zeros (nothing stored) |
| 21 | 1 | reserved |
| 22 | 2 | partition index in the manifest, or 0xFFFF for disk-level data |
| 24 | 32 | BLAKE3 of the original data |

The prelude is inside the sealed payload, so a chunk can be placed and checked even if
the index is lost.

### Manifest (JSON)

Kind (`disk`, `partitions`, `files`), description, tags, the source disk (model,
serial, size, logical and physical sector, GPT/MBR, table id, bus), every partition
entry (offset, length, type, GUIDs, name, attributes, letter, label, file system, its
support status, capture method, bytes captured, consistency, notes, and an optional
`exclusions` list of ranges stored as zeros on purpose), the disk ranges
captured outside partitions, compression and encryption settings, chunk size, live
mode, the file list for file archives, limitations, and the plan hash (BLAKE3 of the
list of extents to capture; a resumed backup must match it).

### Index

80 bytes per chunk: sequence (8), logical offset of the record (8), record length (4),
stored length (4), then the chunk's 56-byte prelude. Restore and browse use it to read
any chunk directly.

### Results (JSON)

Finished time, bytes read and stored, chunk counts (zero, raw, compressed), unreadable
ranges (stored as zeros and listed; a file archive also has `unreadable_files`, each range with
its file's number and its place in that file, optional and written only when there are some),
number of sessions (more than one when the backup
was continued after an interruption), timings per stage, CPU and peak memory, and the
consistency of each volume.

## Trailer (160 bytes)

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `DSBTRAIL` |
| 8 | 2 | major |
| 10 | 2 | minor |
| 12 | 4 | reserved |
| 16 | 16 | archive id |
| 32 | 8 | logical offset of the manifest record |
| 40 | 8 | … of the index record |
| 48 | 8 | … of the results record |
| 56 | 8 | number of chunks |
| 64 | 8 | bytes of original data |
| 72 | 8 | stream length, trailer included |
| 80 | 8 | number of records |
| 88 | 4 | number of parts |
| 92 | 4 | reserved |
| 96 | 32 | records root: BLAKE3 over every record header in order |
| 128 | 32 | MAC (keyed BLAKE3 under the MAC key) when encrypted, else BLAKE3, of bytes 0..128 |

## Validation levels

| Level | What is checked | Needs the key |
|---|---|---|
| Structure | header hash, part headers, every record header CRC and payload hash, sequence, records root, trailer | no (MACs checked when unlocked) |
| Every chunk | structure, plus every chunk opened (authenticated), decompressed, and its BLAKE3 compared with the prelude | yes, if encrypted |
| Read-back (backup only) | every chunk, plus the source read again (while still snapshotted or locked) and compared by hash; not for a piece that overlaps an unreadable range of its own disk or file, a piece that cannot be read again, or a stretch stored as zeros on purpose (see the limits in `BACKUP.md`) | yes |
| Restore test | restored into a disposable virtual disk, partition table and file systems validated, then deleted | yes |

No level claims that a restored system will boot.
