@server-connector
Feature: Connect a protocol client to a ready server

  Scenario: A versioned client exchanges a tagged reply
    Given a loopback server with a typed login hook and a tagging codec
    When the caller's connector logs in and sends a framed request
    Then the client observes the negotiated version and the tagged routed reply
    And the caller can close the client and drain the server

  Scenario: A connector rejects the handshake
    Given a ready server whose handshake the client will reject
    When the connector reports its handshake error
    Then the caller receives the original connector failure
    And the captured server address refuses new connections
