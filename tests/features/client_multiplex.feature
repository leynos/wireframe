Feature: Multiplexed client sessions with header-borne correlation
  A multiplexed session keeps several requests outstanding on one connection
  and routes each reply by the correlation key in the frame header.

  Scenario: Replies arriving in reverse order resolve to their own waiters
    Given a multiplexed session with pending limit 4
    When two requests are issued and answered in reverse order
    Then each request resolves to its own reply

  Scenario: Dropping one waiter does not strand the other
    Given a multiplexed session with pending limit 4
    When two requests are issued and one waiter is dropped
    Then the surviving request resolves to its own reply
    And the abandoned key is retained until its reply arrives

  Scenario: Closing a session settles every waiter
    Given a multiplexed session with pending limit 4
    When two requests are issued and the session is closed
    Then both requests fail with a session-closed error

  Scenario: A full session rejects another request
    Given a multiplexed session with pending limit 1
    When a request is outstanding and a second request is attempted
    Then the second request is rejected at the pending limit
    And closing the session settles the first request
