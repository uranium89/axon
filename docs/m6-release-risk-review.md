# M6 risk review · 2026-12-27

Status: engineering evidence only, not approval to distribute. The parent
[#19](https://github.com/uranium89/axon/issues/19) and
[#20](https://github.com/uranium89/axon/issues/20) remain open. Review at
each milestone. Evidence links are to independently tested changes, not
one complete release-candidate test.

| Risk | Evidence and mitigation | Open trigger |
|---|---|---|
| Unicode/data loss | Atomic buffer batches and String-history oracles, bounded history, real terminal Unicode/CRLF, conflict refusal and opt-in Linux V3 journal. [#105](https://github.com/uranium89/axon/pull/105), [#107](https://github.com/uranium89/axon/pull/107), [#114](https://github.com/uranium89/axon/pull/114), [#120](https://github.com/uranium89/axon/pull/120). Scoped Unix picker reads and full bounded text probes [#125](https://github.com/uranium89/axon/pull/125). | Existing-file compare/rename is not cross-process CAS; Windows parent reparse races and recovery parity are not resolved. A reproducible corruption, silent overwrite or lost edit blocks release. |
| Wire decoding, replay and state reconciliation | Protocol envelope/bounds, one writer, fencing, revisions/hash, exact retry; real local authenticated Chrome replica and failure fixtures, plus deterministic mutation corpus below. | Local loopback only. TLS/remote transport, device/browser/IME, accessibility, and network-profile performance not accepted. |
| Agent privilege escape | [#77](https://github.com/uranium89/axon/pull/77) verifies official OpenCode offline handshake; actual disposable isolated fixture, scoped preview and separately approved patch/undo, timeout and cleanup. | No real provider credentials/network; desktop/web adapter and external model workflow are not accepted. |
| Supply chain | Exact lock and archive hashes, reviewed SPDX graph and notices [#127](https://github.com/uranium89/axon/pull/127); OSV queried 161 exact registry versions at 09:46 UTC with zero matching advisory IDs. Dependabot updates enabled; private Linux/Windows package checks. | Advisory database coverage is not complete; audit new deps, runtime/system libraries, assets and brand before release. Native actual Mac package not tested; no signed publication. |
| GPUI/WASM and accessibility | Native and WASM graph separation, actual browser smoke for DOM fallback; [pinned GPUI feasibility plan](gpui-feasibility.md). | Actual GPU/IME/device and accessibility validation unavailable on current host; no public graphical release. |
| Performance | Actual 100 MiB release CLI probes [#118](https://github.com/uranium89/axon/pull/118), [#123](https://github.com/uranium89/axon/pull/123), [#125](https://github.com/uranium89/axon/pull/125), core/headless benchmarks. | These are uncontrolled single-host observations, not fixed reference-machine p95 gates. #15 remains open for cold/shaping measurement. |
| Scope and naming | P0 implementation and [private pilot report](terminal-pilot-report.md), no uploads, brand checks in [dependency review](dependency-review.md). | #113 other grammars and #121 full ignore semantics pending dependency approval; zero of five independent pilots. Name/CLI trademark clearance and owner approval remain open. |

## Deterministic adversarial mutation corpus (#128)

No new dependency, network call, runtime feature, or coverage-guided fuzz
engine. The affected Rust suite runs three bounded, reproducible tests,
using 64-bit xorshift seed `0xa31d202612270128` (ACK seed XOR `0x9b`):

- V3 recovery: 1,024 multi-byte structural mutations with recomputed
  unkeyed digest. Accepted records re-encode exactly; invalid structure
  is refused. This deliberately does **not** pretend the checksum is
  authentication. Existing per-byte mutation/truncation, invalid tags and
  length tests remain.
- Request: 1,024 mixed byte mutations/arbitrary byte arrays and valid
  corpus entries, fresh actual Authority per case, foreign lease fenced,
  canonical re-encode where valid, every accepted edit verified against
  independent String byte/CRLF boundary oracle, every other outcome must
  preserve original document.
- ACK: 1,024 mixed mutations and valid corpus entries, fresh Authority/
  Replica per case, actual user draft continues typing after sending one
  edit; accepted ACK advances only exact predicted baseline; failed ACK
  retains old confirmed text and later typing.

Local x86_64 results: 47 canonical/977 refused V3 records; 66 accepted
edits/958 other outcomes or refusals; 128 accepted ACKs/896 refusals.
All **3,072 cases** completed without panic or oracle violation. Counts
are observed for the seed on the tested architecture, not line or
branch coverage, not a proof of safety, and not a replacement for actual
coverage-guided fuzzing/resource stress. Run:

```sh
cargo test --locked -p axon-platform v3_structural_mutation_corpus -- --nocapture
cargo test --locked -p axon-protocol --test mutation_corpus -- --nocapture
```

Parent release gates stay open until independent pilots, current-candidate
cross-platform/performance gates, remaining critical threat-model
coverage and explicit maintainer approval are satisfied.
