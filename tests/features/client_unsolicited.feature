Feature: Client routing of unsolicited inbound frames
  A routed client operation classifies every decoded inbound frame before it
  validates correlation, delivers server-initiated frames to a bounded sink,
  and keeps waiting for its own reply.

  Scenario: A routed call returns its reply after a push
    Given a server that pushes a frame before a correlated reply
    When the client makes a routed correlated call
    Then the routed reply payload is 9
    And the unsolicited sink contains payload 1

  Scenario: A routed stream keeps a push in arrival order
    Given a server that pushes a frame between two stream frames
    When the client consumes the routed stream
    Then the routed stream yielded payloads 10 and 20
    And the sink observed 0 frames after reply frame 0
    And the sink observed 1 frames after reply frame 1
    And the unsolicited sink contains payload 1
    And the routed stream terminated cleanly

  Scenario: An overflowing routed call retains the rejected frame
    Given a server that pushes two frames before the reply
    And the client's unsolicited sink has capacity 1
    When the client makes a routed correlated call
    Then the last error is an unsolicited sink full error
    And the connection requires recycling
    And the overflowing call retained payload 2

  Scenario: A routed call with a closed sink reports the loss
    Given a server that pushes a frame before a correlated reply
    And the client's unsolicited sink is closed
    When the client makes a routed correlated call
    Then the last error is an unsolicited sink closed error
    And the connection requires recycling