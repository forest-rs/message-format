# Message Format Catalog Binary Layout (Current)

Status: pre-release working contract. This layout is documented for precision and tests, but is not frozen until the first release.

## Compatibility intent

The loader rejects a different major version. Within the same major version,
it accepts newer minor versions when it can verify the entire program. It
checks the bounds and layout of unknown chunks and skips their contents.
Writers can use those chunks for optional metadata.

Every instruction in `CODE` must be understood by the reader. An unsupported
opcode causes `CatalogError::UnknownOpcode` at load time, even when the header
version matches. When deploying catalogs separately, update readers before
emitting new instructions. The header alone cannot establish compatibility.

## Header

All integers are little-endian.

- Bytes `0..8`: magic = `MFCAT\0\0\x01`
- Bytes `8..10`: `version_major` (`u16`)
- Bytes `10..12`: `version_minor` (`u16`)
- Bytes `12..16`: reserved (`u32`, currently zero)
- Bytes `16..20`: `chunk_count` (`u32`)
- Bytes `20..24`: `chunk_table_offset` (`u32`)

## Chunk table

`chunk_count` entries, each 16 bytes:

- Bytes `0..4`: tag (4-byte ASCII)
- Bytes `4..8`: absolute chunk payload offset (`u32`)
- Bytes `8..12`: chunk payload length (`u32`)
- Bytes `12..16`: reserved (`u32`, currently zero)

Current emitted tags:

- `STRL`: string lengths and UTF-8 bytes
- `LITS`: literal bytes
- `MSGS`: message table
- `CODE`: VM bytecode blob
- `FUNC`: function registry (optional)

## Chunk payload schemas

### `STRL`

- `u32 string_count`
- `string_count` byte lengths in string ID order
- The concatenated UTF-8 strings in the same order, without terminators

Each length from 0 through 254 occupies one byte. The byte `0xff` introduces
a full little-endian `u32` byte length. The writer uses this extended encoding
for lengths of 255 or more. For example, a 255-byte string has the length
encoding `ff ff 00 00 00`.

String IDs are zero-based. The lengths must account for every remaining byte
in the chunk and each string must be valid UTF-8 on its own. Empty strings,
duplicates and arbitrary ID order are supported. The reader builds offsets
from the lengths once when loading the catalog.

### `LITS`

- raw UTF-8 literal bytes (no inner header)

### `MSGS`

- `u32 message_count`
- `message_count` entries of:
  - `u32 name_str_id` (index into `STRL`)
  - `u32 entry_pc` (byte offset into `CODE` body)

### `CODE`

- `u32 code_len`
- `code_len` bytes of VM instructions

#### Literal output followed by an exit

Both instructions emit a single literal event and leave the value stack,
locals and selectors unchanged. Each consumes one unit of instruction fuel.

| Opcode | Bytes | Operands in little-endian order | Control flow |
| --- | ---: | --- | --- |
| `OutSliceHalt` (`0x2B`) | 6 | `u32 offset`, `u8 length` | Stop as for `Halt` |
| `OutSliceJump` (`0x2C`) | 10 | `u32 offset`, `u8 length`, `i32 displacement` | Jump as for `Jmp` |

Offset and length count bytes in `LITS`. Both ends of the slice must be UTF-8
boundaries. The displacement is relative to the end of the instruction and
must target an instruction boundary. A halt requires all selectors to be
closed. For literals longer than 255 bytes, the compiler emits `OutSlice`
followed by a separate exit.

#### Branch on a local case miss

`JmpIfLocalMiss` (opcode `0x34`) occupies nine bytes. All operands are little-endian.

| Byte range | Operand |
| --- | --- |
| `1..3` | Initialized local slot, `u16` |
| `3..5` | Case key in `STRL`, `u16` |
| `5..9` | Signed displacement from the next instruction, `i32` |

The VM compares the stored local using the same rules as `SelectLocal` and
`CaseStr`. A match falls through. A miss takes the relative jump. Neither
path changes the value stack or the enclosing selector. The verifier checks
the string reference, the jump boundary and definite local initialization,
then follows both paths.

The compiler can use this instruction for a nested single-key match that
inherits the enclosing fallback. Wider slots or string IDs use the general
select sequence. Existing catalogs remain readable. Readers that predate
`0x34` reject it as an unknown opcode.

#### Literal match table

`CaseTable` (`0x35`) compares the active selector against a column of
primary keys. The first match selects a row. The VM then compares that
row's secondary keys against the named local slots in order, using the
same comparison as `JmpIfLocalMiss`. A missing primary key or the first
secondary mismatch selects the fallback. The VM emits exactly one literal
event and continues after the table. The value stack and active selector
are unchanged. The instruction costs one fuel unit plus one per key examined.

All integers are unsigned and little-endian. The four-byte header includes
the opcode. The counts below exclude the fallback.

| Item, in wire order | Encoding |
| --- | --- |
| Header | `0x35`, `u8` secondary column count C, `u16` row count R |
| Secondary local slots | C × `u16` |
| Primary key IDs in `STRL` | R × `u16` |
| Secondary key IDs in `STRL` | R × C × `u16`, row-major |
| Row literals, then fallback | (R + 1) × (three-byte offset, one-byte length) in `LITS` |

The total instruction width is `8 + 2*C + R*(6 + 2*C)` bytes. Only the
opcode is an instruction boundary. All key IDs and UTF-8 slice boundaries
must be valid, and every secondary slot must be initialized. With zero
secondary columns a primary hit immediately emits that row's literal.

The compiler uses this layout for multiple literal arms with a shared
literal fallback. Each secondary test must be a checked, optionless string
local with a single key and an inherited miss. General branches handle
other bodies, projections, fallback paths and operands too large to encode.

### `FUNC` (optional)

- `u32 func_count`
- `func_count` entries of:
  - `u32 name_str_id` (index into `STRL`, e.g. `"number"`)
  - `u32 option_count`
  - `option_count` pairs of:
    - `u32 key_str_id` (index into `STRL`)
    - `u32 value_str_id` (index into `STRL`)

The `FUNC` chunk registers named functions with their static options. The runtime uses it to build the host function table (e.g. `BuiltinHost`). When absent, the function table is empty.

## Loader invariants enforced today

- Header and chunk-table bounds are validated.
- Required chunks (`STRL`, `MSGS`, `CODE`) must exist exactly once. Optional chunks (`LITS`, `FUNC`) may appear at most once.
- Chunk ranges must not overlap and must point to payload bytes (not into the chunk table).
- Instruction decode must be complete and aligned.
- Jump targets must land on instruction boundaries.
- Message entry points must be instruction boundaries and have reachable `HALT`.
- String and literal backing bytes must be valid UTF-8.
- Stack underflow on any reachable path is rejected at catalog load.
