Feature: Unified codec pipeline
  All outbound frames pass through the FramePipeline before reaching the wire,
  ensuring consistent fragmentation and metrics regardless of response origin.

  Scenario: Handler response round-trips through the unified pipeline
    Given a wireframe echo server with a buffer capacity of 512 bytes
    When the client sends a 5-byte payload
    Then the handler receives the original payload
    And the client receives a response matching the original payload

  Scenario: Fragmented response passes through the unified pipeline
    Given a wireframe echo server with a buffer capacity of 512 bytes and fragmentation enabled
    When the client sends a fragmented 1200-byte payload
    Then the handler receives the reassembled payload
    And the client receives a fragmented response matching the original payload
    And the response correlation is 7

  Scenario: A response at the fragment payload cap passes through unfragmented
    Given a wireframe echo server with a buffer capacity of 512 bytes and fragmentation enabled
    When the client sends a fragmented payload at the fragment payload cap
    Then the handler receives the reassembled payload
    And the client receives an unfragmented response matching the original payload
    And the response correlation is 7

  Scenario: A response one byte past the fragment payload cap is fragmented
    Given a wireframe echo server with a buffer capacity of 512 bytes and fragmentation enabled
    When the client sends a fragmented payload one byte past the fragment payload cap
    Then the handler receives the reassembled payload
    And the client receives a fragmented response matching the original payload
    And the response correlation is 7

  Scenario: A failing second fragment write stops the response
    Given a wireframe echo server with a buffer capacity of 512 bytes, fragmentation enabled and a failing second write
    When the client sends a fragmented payload one byte past the fragment payload cap
    Then the handler receives the reassembled payload
    And the client observes a single fragment before the connection closes

  Scenario: Small payload passes through the pipeline unfragmented
    Given a wireframe echo server with a buffer capacity of 512 bytes and fragmentation enabled
    When the client sends a 16-byte payload
    Then the handler receives the original payload
    And the client receives an unfragmented response matching the original payload

  Scenario: Multiple sequential requests pass through the pipeline
    Given a wireframe echo server with a buffer capacity of 512 bytes
    When the client sends 5 sequential 8-byte payloads
    Then the handler receives all 5 payloads in order
    And the client receives 5 responses matching the original payloads

  Scenario: Disabled fragmentation passes large payloads unchanged
    Given a wireframe echo server with a buffer capacity of 512 bytes
    When the client sends a payload one byte past the fragment payload cap
    Then the handler receives the original payload
    And the client receives an unfragmented response matching the original payload
    And the response correlation is 7
