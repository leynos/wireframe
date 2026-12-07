@client_frame_codec
Feature: Client framing with the server's frame codec
  A protocol author writes one frame codec and installs it on both the
  server and the client, so the two ends share a single framing definition.

  Scenario: Client and server share a non-default frame codec
    Given a frame-codec echo server framing with the MySQL example codec
    And a frame-codec client framing with a MySQL codec limited to 1024 bytes
    When the frame-codec client sends a request with correlation 7
    Then the frame-codec client receives the echoed reply with correlation 7
    And the frame-codec server handled 1 request

  Scenario: Streaming sends respect the codec's frame limit
    Given a frame-codec peer that records MySQL frames
    And a frame-codec client framing with a MySQL codec limited to 64 bytes
    When the frame-codec client streams a 200 byte body behind a 4 byte header
    Then no recorded frame-codec payload exceeds 64 bytes
    And the recorded frame-codec payloads carry the 200 byte body

  Scenario: Streaming send rejects a header that fills the codec's frame limit
    Given a frame-codec peer that records MySQL frames
    And a frame-codec client framing with a MySQL codec limited to 64 bytes
    When the frame-codec client streams a 200 byte body behind a 64 byte header
    Then the frame-codec client reports an invalid streaming request
    And no frame-codec payload is recorded
