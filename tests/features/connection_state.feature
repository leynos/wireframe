Feature: Per-connection state in handlers
  One prepared application serves every connection, so state that belongs to
  one connection is built by connection setup and lent to that connection's
  handlers and middleware.

  Scenario: concurrent connections keep separate sessions
    Given a wireframe server that keeps a session for each connection
    When alice and bob log in on separate connections
    Then each client is told its own name by every kind of route
    And each client is told its own peer address
    And the two connections report different identifiers

  Scenario: teardown receives the session its handlers changed
    Given a wireframe server that keeps a session for each connection
    When carol logs in, asks who she is, and disconnects
    Then teardown receives one session named carol
    And that session counted two requests through the middleware
    And that session was built from the connection's published identity
