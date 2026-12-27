@codec_driver_boundary
Feature: The codec driver owns transport-frame emission
  Packets reach the socket through the codec driver in a fixed stage order,
  and already-encoded frames are written as given.

  Scenario: A handler reply is framed once and hooked once
    Given a server using the default codec with a recording before-send hook
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the length prefix followed by the serialized envelope
    And the hook observed exactly one codec-wrapped frame
    And the codec boundary teardown finishes cleanly

  Scenario: A fragmented reply is written contiguously and in order
    Given a server whose frame budget splits the reply into three fragments
    When a client sends one request and reads until the final fragment
    Then the fragment indices are 0, 1 and 2
    And only the last fragment is marked final
    And the codec boundary teardown finishes cleanly

  Scenario: A protocol-native codec keeps its own header
    Given a server using the fixed-header example codec
    When a client sends one request and reads one reply frame
    Then the reply bytes equal the fixed header followed by the serialized envelope
    And the codec boundary teardown finishes cleanly

  Scenario: A pushed frame is written as given
    Given a server that pushes one codec frame during connection setup
    When a client connects and reads one frame
    Then the frame bytes equal the pushed frame's encoding
    And the codec boundary teardown finishes cleanly

  Scenario: A serialization failure writes nothing
    Given a server whose serializer rejects the reply
    When a client sends one request and reads until the connection closes
    Then no reply bytes were received
    And the codec boundary teardown finishes cleanly

  Scenario: A write failure stops the fragment batch
    Given a connection over an in-memory stream that fails its second write
    When a handler replies with a payload that needs three fragments
    Then the peer received exactly the first fragment frame
    And the connection ended with a write error
    And the codec boundary teardown finishes cleanly

  Scenario: Client requests and streamed bodies use the same framing
    Given a client using the default codec against a raw byte peer
    When the client sends one request and one two-chunk streaming body
    Then every frame the peer reads equals the expected layout for its payload
    And the codec boundary teardown finishes cleanly
