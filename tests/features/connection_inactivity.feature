@connection_inactivity
Feature: Connection inactivity deadline
  A connection expires its inactivity deadline when it completes no message
  for the configured period, and the protocol decides what happens next.

  Scenario: An idle connection is closed when its deadline expires
    Given a connection that expires after 60 seconds of inactivity
    When the peer sends nothing
    Then the connection closes after 60 seconds
    And the protocol observes one expiry
    And the connection's teardown has run once

  Scenario: An unfinished frame does not postpone the expiry
    Given a connection that expires after 60 seconds of inactivity
    When the peer sends an unfinished frame after 45 seconds
    Then the connection closes after 60 seconds
    And the connection's teardown has run once

  Scenario: A completed message restarts the period
    Given a connection that expires after 60 seconds of inactivity
    When the peer sends a complete request after 45 seconds
    Then the connection closes after 105 seconds
    And the connection's teardown has run once

  Scenario: The application re-arms a deadline it owns
    Given a connection whose deadline only the application re-arms
    When the application records activity after 45 seconds
    Then the connection closes after 105 seconds
    And the protocol observes one expiry
    And the connection's teardown has run once

  Scenario: The protocol sends a closing frame on expiry
    Given a connection whose protocol sends a notice when it expires
    When the peer sends nothing
    Then the peer receives the notice before the connection closes
    And the connection closes after 60 seconds
    And the connection's teardown has run once
