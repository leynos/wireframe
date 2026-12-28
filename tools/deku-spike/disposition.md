# Migration dependencies after the layout experiment

The [spike](README.md) informs the comparative prototype in 21.1.4. The
prototype still needs 21.1.1–21.1.3. None of those tasks, the serializer
migration or a release is certified by these fixtures.

## Before and after

Each row retains the linked issue's acceptance criteria. The last column
records what changes before implementation. A candidate for alpha3 requires an
explicit maintainer decision on [#1120][spike]. No fallback backend or change
to deployed bytes is implicit in that decision.

| Issue               | Original dependency and goal             | Revised scope and evidence needed                                                                                                                                                                                                                                                                                       |
| ------------------- | ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [#1121][contract]   | Spike → layout contract                  | Separate the demonstrated two-word declaration from the full grammar. Specify consumed bits, incomplete input, trailing data, invalid fields and terminal refusal. Review the consumer matrix and resource model before selecting a backend.                                                                            |
| [#1122][primitives] | #1121 → private reader and writer        | Restrict direct output to layouts with a checked size and forward writes. Guard generic counts before decoding. The 256-word truncated probe allocated 512 bytes without preflight. Budget scratch, depth, work and last-owner retention with RFC 0007 reservations. Test failure and cancellation.                     |
| [#1123][derive]     | #1121 and #1122 → derives                | Expand beyond the fixed request macro only for verified field combinations. Test renamed consumers, external tags, contradictory lengths, unsupported seeks and source-local diagnostics on the minimum compiler.                                                                                                       |
| [#1124][serializer] | #1122 → serializer                       | Revise #538 before EP-M1. Remove the measured P-byte copy when the default client wraps a shared range. Include the two #1140 hand-offs. Require production address, allocation and copy witnesses on both codecs, raw responses and clients before switching the roadmap guard. Keep EP-M2 and hook mutation separate. |
| [#1125][dispatch]   | #1123 and #1124 → dispatch               | Reuse the reviewed 21.1.1 boundary from #1137 once available. Require bounded assembly and driver settlement before integrated exchanges. Preserve reply context, scoped access and cancellation fencing. Track the existing inbound copy with #1141.                                                                   |
| [#1126][prefix]     | #1123 → preambles                        | Retain typed rejection and the 1 KiB cap. Use the bounded prefix reader, test every split and preserve coalesced bytes. Review deployed fixed-width prefixes separately from ordinary messages.                                                                                                                         |
| [#1127][framing]    | #1123 and #1124 → bundled formats        | Capture independent standard Bincode envelope and FRAG vectors before replacement. Prove width transitions, retained metadata and expiry. Require explicit versioning for changed peer bytes.                                                                                                                           |
| [#1128][peers]      | #1125–#1127 → conformance                | Feed the fixtures into 21.1.4 after its prerequisites. Require independent RFC 0008 raw peers and pinned mxd cases, bounded denial, cancellation and extension probes. The fixed-header benchmark cannot qualify Hotline.                                                                                               |
| [#1129][retire]     | #1128 → retirement                       | Audit both published crates and all feature graphs. Require reviewed replacement measurements, independent peer evidence, packaged consumers and release-candidate checks before removing Bincode.                                                                                                                      |
| [#1133][writer]     | Spike closure and disposition → planning | Retain this dependency even on rejection. Compare direct and segmented output against measured framing, include scalar fallback and partial-write ownership. Defer implementation beyond the alpha commitments.                                                                                                         |

## Amendments for review

ADR 0004 retains codec choice. ADR 0005 describes the serializer bridge. The
[proposed native contract][native] scopes its amendments to native protocols.
Keep ADR 0031's connection view and the RFC 0003 adapter boundary. Use RFC 0004
for the sole writer and settlement, RFC 0005 for negotiation, RFC 0006 for
framing and RFC 0007 for admission. A local limit check supplies no
hierarchical reservation. A movable request needs owned or charged storage and
`Send`. A scoped borrow may stay local.

Keep ADRs 0008–0010 and accepted [ADR 0030 Option A][option]. Apply the
2026-12-23 alpha amendment to ADR 0009. Migrate callers together without a
source shim or automatic sunset. Preserve historical Bincode controls until
equivalent evidence receives review. The [#538 draft][plan] needs a revised
backend example, checked output contract, feature matrix and witnesses after
the decision. Leave 11.1.1 packet storage, 11.1.2 serializer work and 12.2.1
hook work distinct. The actor work merged in [#1138][actor] does not change the
serializer contract. Timing calibration in [#1134][timing] can follow.

## Proposed review order

After authorization, stack #1121 → #1122 → #1123. Branch #1124 from the bounded
primitives if the declarations are still in review. Branch #1126 from the
declarations. Wait for both #1123 and #1124 before starting independent #1125
and #1127 reviews. GitHub stacks are linear, so use a common landed base at
joins. Stack #1129 above #1128 only after the conformance evidence has been
reviewed. Keep #1133 separate from these implementation branches.

[spike]: https://github.com/leynos/wireframe/issues/1120
[contract]: https://github.com/leynos/wireframe/issues/1121
[primitives]: https://github.com/leynos/wireframe/issues/1122
[derive]: https://github.com/leynos/wireframe/issues/1123
[serializer]: https://github.com/leynos/wireframe/issues/1124
[dispatch]: https://github.com/leynos/wireframe/issues/1125
[prefix]: https://github.com/leynos/wireframe/issues/1126
[framing]: https://github.com/leynos/wireframe/issues/1127
[peers]: https://github.com/leynos/wireframe/issues/1128
[retire]: https://github.com/leynos/wireframe/issues/1129
[writer]: https://github.com/leynos/wireframe/issues/1133
[actor]: https://github.com/leynos/wireframe/pull/1138
[timing]: https://github.com/leynos/wireframe/issues/1134
[native]: ../../docs/adrs/adr-0033-native-wire-contract.md
[option]: ../../docs/adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md
[plan]: ../../docs/execplans/issue-538-plan-zero-copy-serializer-output-migration.md
