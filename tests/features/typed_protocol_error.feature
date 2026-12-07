@typed_protocol_error
Feature: A typed protocol error reaches the protocol error hook
  A protocol installed with with_protocol may declare any error type. When a
  streamed reply fails with that type, the stream ends without a terminator
  and the protocol's handle_error hook receives the typed value. An error of a
  type the protocol does not declare never reaches the hook.

  Background:
    Given a server whose protocol declares a typed error

  Scenario: A streamed reply raises the declared error type
    When the client requests the reply that raises the declared error
    Then the client receives 1 data frame before the connection closes
    And the protocol error hook receives the declared error
    And the failed command still completes
    And the server shuts down cleanly

  Scenario: A streamed reply raises an undeclared error type
    When the client requests the reply that raises an undeclared error
    Then the client receives 1 data frame before the connection closes
    And the protocol error hook receives nothing
    And the failed command still completes
    And the server shuts down cleanly
