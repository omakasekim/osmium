# Changelog

## [0.4.2] - 2027-01-02

Archives are unchanged: v2 and v3 output is byte-identical to 0.4.1.

### Changed
- Compression and decompression take about a fifth to a third less time. 34 MB of text with
  the same table size as `enwik8`, one core of a 2.1 GHz Xeon: 293 s -> 198 s to compress and
  244 s -> 190 s to decompress. Not timed on Apple silicon yet.
  The bit histories and run entries of the current byte are kept in a small working copy, all
  table lookups of a nibble are started together so that their cache misses overlap, and the
  mixers work on fixed-size arrays of 16-bit inputs that the compiler can turn into vector
  instructions. There is no new unsafe code and no new dependency.

### Fixed
- `osmium` aborted when its standard output was closed early or could not be written
  (`osmium i x.osm | head -1`, a full disk). A reader that stops early is no longer an error,
  and a failed write is reported with exit status 1.
- `osmium c` and `d` aborted, and lost their work, when nobody read their messages any more
  (`2>&1 | head -1`). Messages that cannot be written are now dropped.
- `-j` was ignored when compressing a stream: `osmium c - out -b 128K -j 4` used one core. It now
  encodes that many blocks at once and keeps that many in memory. The archives are the same.
- A result is flushed to the disk before it takes the place of an existing file, so a power
  cut can no longer leave an empty file under the old name.

### Documented
- What the damage check for `OSM\x02` can't see: a wrong length in the header of an empty file
  or one that ends in `0xFF` bytes. The format has no room to tell these apart; v3 does.

### Added
- Tests that pin the exact bytes of v2 and v3 archives, damage archives at random in both
  decoders, and run the program with closed outputs.

## [0.4.1] - 2026-12-24

Archives are unchanged: v2 and v3 output is byte-identical to 0.4.0.

### Fixed
- A damaged `OSM\x02` archive decompressed to garbage with exit status 0, and `v` called it
  "verified OK". The decoder now checks that it ends exactly at the end of the data, in the
  state the encoder recorded there. In a test on a 1.2 KB archive, each of 198 single-bit
  errors was found; bytes added at the end are found as well.
- An archive that claimed a false length kept the decoder busy long after its data had run
  out, up to 65,536 output bytes per input byte. Decoding now stops when the data ends.
- `osmium d - out` replaced `out` before the input had been checked, so a damaged stream
  destroyed the old file and left a partial one. Results are now written to a temporary file
  in the same folder and take the name `out` only when they are complete.
- `osmium c file file` and `osmium d file file` replaced the only copy of the input. They are
  now refused.
- Archives and presets with tables too large for a 32-bit program (`-l 7`, `--table-bits 22`)
  aborted the browser build, which then stayed unusable. They are now an error.
- `-j` with a huge number aborted when the threads could not be started. At most 256 are used.
- The progress display for decompression assumed a ratio of 5 and could pass 100%.

### Changed
- `Error` has a new variant, `TooLargeForPlatform`.

## [0.4.0] - 2026-12-22

### Changed
- Context slot tables are now allocated zeroed (16-byte aligned `calloc` block, aligned to
  64 bytes by hand) instead of `vec![EMPTY_BUCKET; n]`, which wrote every byte up front
  (about 5.5 GiB at `table_bits = 23`). Pages are committed only when the model touches them.
  The bitstream is unchanged: archives are byte-identical to 0.3.0 (checked on v2, v3 `-l 7`
  multi-block, and `-l 3 -x`).
- Decompressing a 601-byte `-l 7` archive of 2 KB: 0.57-0.60 s and 3.1-3.5 GB peak RSS ->
  0.08 s and 0.94 GB. A 32 x 1 KiB-block `-l 7` archive with `-j 4`: 25.8 s -> 9.2 s.
  Declaring `table_bits = 23` in a tiny archive no longer costs the full table write per block
  and worker; memory now grows with the data actually decoded. Default (auto preset) speed on a 9.3 MB text is unchanged.

## [0.3.0] - 2026-11-24

### Added
- **Framed `OSM\x03` archive format** alongside full backward compatibility with `OSM\x02`:
  - `osmium::compress` and plain `osmium c` continue to emit byte-identical `OSM\x02` files, while `osmium::decompress` and `osmium d` decode both `OSM\x02` and `OSM\x03`.
  - Pure-Rust, zero-dependency per-block Castagnoli CRC-32C and whole-stream SHA-256 (FIPS 180-4) integrity verification.
  - Configurable memory presets (`--level 1..7` or `--table-bits 12..23`), scaling table memory from ~7 MiB (`level 1`, `table_bits = 13`) up to ~9 GiB (`level 7`, `table_bits = 23`), plus `level 0` (auto).
  - Independent block framing (`--block-size`) with deterministic multi-threaded compression and decompression (`--threads`), producing byte-for-byte identical archives regardless of thread count.
- **Reversible UTF-8 / case / markup text preprocessor (`--transform` / `-x`, `osmium::transform`)**:
  - Two composable bijective passes using bytes illegal in valid UTF-8 (`0xC0`, `0xC1`, `0xF5..=0xFF`) for zero escaping overhead on UTF-8 text and 100% lossless round trips on arbitrary binary data.
  - Folds ASCII capitalization (`CAP_ONE` / `CAP_WORD`) and compacts frequent Wikipedia/XML/English tokens before context mixing.
- **Streaming I/O and new CLI subcommands**:
  - `osmium::compress_stream` and `osmium::decompress_stream` over `std::io::Read` / `std::io::Write` in bounded block memory, exposed in the CLI via `-` for stdin/stdout.
  - `osmium i <archive> [--json]` (`osmium::inspect`): inspects `OSM\x02`/`OSM\x03` headers, blocks, and digests without decompressing.
  - `osmium v <archive> [--json]` (`osmium::verify`): verifies bitstream and checksum integrity.
  - `osmium a <input> [--json]` (`osmium::analyze`): reports order-0 Shannon entropy, coded bits/byte, per-stage cross-entropy (`m1..m4`, `mf`, `a1..a4`, `ms`, `final`), short/long match hit rates, and slot hit rates across all 19 context models.
  - `--json`, `--version`, and `--help` flags across the CLI.
- **Browser WebAssembly exports (`web/`)**:
  - Preserves `compress` and `decompress` (now decoding both `OSM\x02` and `OSM\x03`), and adds `compress_v3`, `inspect_json`, `verify_json`, `analyze_json`, and `version`.

### Fixed
- Hardened `OSM\x02` and `OSM\x03` decoders against hostile headers (32-bit `usize` truncation on `wasm32`, oversized pre-allocation before reading payload, short `<16`-byte `OSM\x02` buffers, invalid flags/table bits, trailing data, and truncated/corrupted transform streams).
- Guarded `match_tab` and `LongMatch::tab` position writes against 32-bit wraparound above 4 GiB.
- Implemented `std::error::Error` for `osmium::Error`.

## [0.2.0] - 2026-11-22

### Changed (new archive format: 0.2.0 does not read 0.1.0 files)
- Bit histories with adaptive state maps replace direct counters: one byte per bit context in
  16-byte, 4-way set-associative slots, so four times as many contexts fit in the same memory.
- Run model (last byte and repeat count per context), two indirect contexts, a 24-byte
  long-match model, and contexts for order 5, line column, skip-word, markup plus word and
  previous word plus byte.
- A fourth mixer selected by which high-order contexts have been seen; lower learning rates.
- A fourth SSE stage keyed by match state, and a learned combination of the SSE outputs.
- Inputs over 512 MB use tables twice as large (about 9 GB in total).

### Results
- enwik8: 20,312,078 -> 18,485,784 bytes (1.479 bits/byte), verified round trip.

## [0.1.0] - 2026-11-22

First release. enwik8 20,312,078 bytes, enwik9 168,149,041 bytes, both verified.
