Feature: Native protocol adapters
  Two unrelated protocols are served through one adapter API without an envelope.

  Scenario: A Modbus read reply copies the transaction and unit identifiers
    Given a running Modbus TCP toy server
    When a peer sends the read-holding-registers fixture with transaction 1 and unit 0x11
    Then the reply bytes equal the Modbus read reply fixture
    And the reply carries transaction 1 and unit 0x11

  Scenario: A Modbus handler sets an exception status that differs from the request
    Given a running Modbus TCP toy server
    When a peer sends a request for unsupported function 0x2B
    Then the reply function code is 0xAB
    And the reply exception code is 0x01

  Scenario: Boundary transaction identifiers are present tokens
    Given a running Modbus TCP toy server
    When a peer sends read requests with transactions 0x0000 and 0xFFFF
    Then each reply carries its own transaction identifier

  Scenario: A Hotline reply and a server notification share a numeric identifier
    Given a running Hotline toy server with a completed handshake
    When a peer sends a login transaction with identifier 1
    Then a direct reply arrives with identifier 1, reply marker 1 and type 0
    And a notification arrives with identifier 1 and reply marker 0

  Scenario: An unmatched Hotline reply is consumed without output or warning
    Given a running Hotline toy server with a completed handshake
    When a peer sends a reply frame that matches no request
    And the peer then sends a login transaction with identifier 7
    Then the only reply frame received answers identifier 7
    And no warning was logged

  Scenario: A malformed Modbus header closes the connection without a reply
    Given a running Modbus TCP toy server
    When a peer sends a header whose protocol identifier is 1
    Then the connection closes
    And no reply bytes were received

  Scenario: A handler sees the documented connection and request fields
    Given a running Modbus TCP toy server with a recording handler
    When a peer sends the read-holding-registers fixture for unit 0x11
    Then the handler observed the peer address, a connection identifier, the setup value and unit 0x11
    And the handler did not observe the transaction identifier
