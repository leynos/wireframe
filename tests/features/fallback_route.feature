Feature: Unknown message identifiers reach a fallback route

  A buffered message whose identifier has no registered route is answered by
  the application's fallback when one is registered. The fallback sees the
  original identifier and correlation identifier. Without a fallback the
  message is logged and dropped exactly as before, and an empty fallback reply
  writes nothing while the connection keeps serving.

  Scenario: An unregistered identifier reaches the fallback and is answered
    Given an app with a fallback route
    When an unregistered message with identifier 9001 and correlation 42 arrives
    Then the reply carries payload "unknown" with identifier 9001
    And the fallback receives identifier 9001 and correlation 42 with payload "ping"
    And the fallback connection ends without error

  Scenario: Without a fallback an unregistered identifier is logged and dropped
    Given an app without a fallback route
    When an unregistered message with identifier 9001 and correlation 42 arrives
    Then no reply arrives
    When a request to the control route identifier 1 arrives
    Then the reply carries payload "known" with identifier 1
    And a warning is logged for the unregistered identifier
    And the fallback connection ends without error

  Scenario: An empty fallback reply writes nothing and the connection continues
    Given an app whose fallback returns an empty response
    When an unregistered message with identifier 9001 and correlation 42 arrives
    Then no reply arrives
    When a request to the control route identifier 1 arrives
    Then the reply carries payload "known" with identifier 1
    And the fallback connection ends without error