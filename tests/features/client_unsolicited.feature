Feature: Client routing of unsolicited inbound frames
  A routed client operation classifies every decoded inbound frame before it
  validates correlation, delivers server-initiated frames to a bounded sink,
  and keeps waiting for its own reply.

  Scenario: A routed call returns its reply after a push
    Given a server that pushes a frame before a correlated reply
    When the client makes a routed correlated call
    Then the routed reply payload is 9
    And the unsolicited sink observed 1 frames
    And unsolicited sink frame 0 payload is 1

  Scenario: A routed stream keeps a push in arrival order
    Given a server that pushes a frame between two stream frames
    When the client consumes the routed stream
    Then the routed stream yielded 2 reply frames
    And routed stream frame 0 payload is 10
    And routed stream frame 0 observed 0 sink frames
    And routed stream frame 1 payload is 20
    And routed stream frame 1 observed 1 sink frames
    And unsolicited sink frame 0 payload is 1
    And the routed stream terminated cleanly

  Scenario: An overflowing routed call retains the rejected frame
    Given a server that pushes two frames before the reply
    And the client's unsolicited sink has capacity 1
    When the client makes a routed correlated call
    Then the last error is an unsolicited sink full error
    And the connection requires recycling
    And the rejected frame payload is 2

  Scenario: A routed call with a closed sink reports the loss
    Given a server that pushes a frame before a correlated reply
    And the client's unsolicited sink is closed
    When the client makes a routed correlated call
    Then the last error is an unsolicited sink closed error
    And the connection requires recycling