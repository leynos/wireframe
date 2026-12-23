# Wireframe — terms of reference

Draft v0.1, 23 December 2026. For protocol implementers, maintainers and
reviewers. Maintainer approval remains open. This draft records product intent
and gives reviewers a basis for assessing the [router design][design] and
[roadmap][plan]. It makes no release commitment.

The evidence base is the original design (§§4.1–4.4), the [protocol
survey][survey] and the [mxd migration example][native] at Wireframe revision
`96c3cd6451a8`, together with the maintainer's clarification on 23 December
2026. Known facts below describe that evidence. Goals and measures describe
the proposed acceptance standard. Assumptions and questions remain open.

## 1. Background and motivation

A developer implementing an existing binary protocol often controls only one
end of the connection. The other peer already knows where each field belongs
and which reply it expects. A library can successfully exchange messages with
itself while producing bytes that the peer cannot read.

Wireframe exists to let developers describe that external contract once and
work with typed requests and replies. In the documented mxd integration, the
server already understands the Hotline header but must translate it into a
second envelope for routing. Removing the translation solves only part of
the problem if developers still have to parse every ordinary field by hand.

## 2. Domain

A *frame* is a unit the receiver can delimit on the wire. Its *envelope*
carries protocol information such as a length or transaction identifier.
A *message* is a logical operation or reply. It can span frames. The same
bytes can mean different things in different session phases. A *layout*
defines how to interpret those bytes, including any information supplied
by the envelope or session. *Correlation* associates a reply with the
operation that prompted it.

## 3. Existing solutions and prior art

The [survey][survey] distinguishes parsing a packet from serving a complete
exchange. A protocol-specific implementation can handle both but leaves the
next team to solve framing, dispatch and resource management again. A general
object format helps peers free to choose an encoding. It cannot dictate the
representation to an existing peer. Hand-written readers preserve that freedom
but repeat offsets, validation and byte-order decisions across message types.

## 4. Users and stakeholders

- Primary users implement Rust clients, servers and gateways for specified
  protocols. They need to add operations without rewriting connection logic.
- Secondary users maintain application handlers and test interoperability.
  They need typed inputs and failures they can relate to a protocol rule.
- Operators need predictable resource use. Peer implementers need stable
  exchanges. Reviewers need independent evidence for each supported subset.
- Teams seeking a finished implementation of a particular protocol or a
  graphical prototyping tool fall outside the intended audience.

## 5. Job to be done

When I have a wire specification and a peer I cannot change, I want to
describe its frames and messages in Rust so that my handlers receive the
right values and the peer accepts my replies, without my having to maintain
a second protocol inside the application.

## 6. Scope

### 6.1. Goals

- G1. Preserve the peer's envelope, field representation, session semantics
  and reply identity across interchangeable framing implementations.
- G2. Let implementers declare ordinary layouts and associate each operation
  with its request and permitted completion types. Keep unusual field rules
  local to the protocol that needs them.
- G3. Make the cost and failure behaviour of receiving, retaining and
  replying to messages predictable under explicit limits.

### 6.2. Non-goals

- Peer specifications govern the bytes. Wireframe need not define a common
  application format, route number or transaction identifier.
- Protocol authors own business rules, negotiation policy and exceptional
  encodings. Examples cover named subsets and confer no claim of complete
  protocol compliance.
- Alpha interfaces may change with their callers. A deployed peer's wire
  obligations require a separate evidence-based assessment.

## 7. Success criteria

- S1 (G1). For Hotline and Modbus TCP, an independent peer or specification
  fixture gives the expected request values and reply bytes. Both exchanges
  pass without a second envelope or changes to the peer.
- S2 (G2). Reviewers can trace ordinary fields to declarations, see a
  mismatched handler fail to compile and observe invalid input stop before
  handler invocation. Each exceptional field has a documented reason.
- S3 (G3). At and beyond each configured boundary, tests show the expected
  acceptance or refusal and account for retained storage through completion
  and cancellation. No limit refusal triggers a second decoding attempt.

These checks establish implementation fitness. For user outcomes, review the
mxd migration and the next independent integration with their maintainers.
Record which routine field readers, duplicate representations and manual
dispatch decisions remain and why. Repeated work across both integrations
challenges G2 even if the fixtures pass. Adoption evidence remains open.

## 8. Constraints and assumptions

### 8.1. Hard constraints

- C1 (G1, G2). The external specification controls the layout. The framework
  must accommodate independent envelope codecs and context-dependent types.
- C2 (G3). A peer's declared length alone cannot authorize allocation.
  Retained data continues to count while any owner still holds it.

### 8.2. Assumptions

A1. Hotline and Modbus TCP expose enough variation to identify a useful
first set of declarations. Test this assumption against phase-dependent
database messages and a compressed name before generalizing the vocabulary.

### 8.3. Dependencies

Independent vectors and redistribution permission gate publication of each
fixture set. Derive vectors from the specification if reuse rights remain
unclear. Access to a downstream maintainer gates outcome validation only.

## 9. Open questions

- Q1. Where should declarations end? Compare repeated field rules and custom
  code across the five [design cases][cases] before choosing the public
  vocabulary. Record the decision and its alternatives for review.
- Q2. Which existing deployments rely on framework-defined bytes? Inventory
  peer evidence before changing any such representation. Record an explicit
  migration decision for each confirmed obligation.

Owners for Q1 and Q2 remain unassigned. This draft supports design review
and comparative experiments. Neither question prevents fixture design.

[design]: rust-binary-router-library-design.md
[plan]: roadmap.md
[survey]: wire-protocol-gap-analysis-survey.md
[native]: rfcs/rfc-0003-native-message-adapter-boundary.md#mxd-migration-example
[cases]: rust-binary-router-library-design.md#protocol-conformance-cases
