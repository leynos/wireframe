@connection_close
Feature: Server-initiated connection close
  An application closes one connection from the handler that is answering it,
  from another task that holds its push handle or identifier, or by stopping
  the server with a drain deadline. The peer reads the output the connection
  had already accepted, and then the end of the stream.

  Background:
    Given a server whose farewell route closes its connection after replying
    And a client connected to that server

  Scenario: A handler closes its own connection after its reply
    When the client requests the farewell route
    Then the client reads the farewell reply
    And the client reads the end of the stream
    And connection teardown has run once

  Scenario: Another task pushes a final frame and closes gracefully
    When another task pushes a final frame and closes the connection gracefully
    Then the close reports that accepted output was flushed
    And the client reads the final frame
    And the client reads the end of the stream
    And connection teardown has run once

  Scenario: Closing a closed connection is a reported no-op
    When another task closes the connection immediately
    And another task closes the connection immediately
    Then the close reports that the connection was already closed
    And the client reads the end of the stream
    And connection teardown has run once

  Scenario: A draining stop writes a frame queued before the stop
    When a final frame is queued and the server stops with a drain deadline
    Then the client reads the final frame
    And the client reads the end of the stream
    And the server finishes draining
