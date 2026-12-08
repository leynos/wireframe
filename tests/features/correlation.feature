Feature: Multi-packet response correlation
  Scenario: Streamed frames reuse the request correlation id
    Given a correlation id 7
    When a stream of frames is processed
    Then each emitted frame uses correlation id 7

  Scenario: Multi-packet responses reuse the request correlation id
    Given a correlation id 11
    When a multi-packet channel emits frames
    Then each emitted frame uses correlation id 11

  Scenario: Multi-packet responses keep their own correlation ids without a request id
    Given no correlation id
    When a multi-packet channel emits frames
    Then each emitted frame keeps its own correlation id

  Scenario: Follow-ups keep their own correlation ids after the reply
    Given a correlation id 7
    When a response with follow-ups is processed
    Then the reply uses correlation id 7
    And each follow-up keeps its own correlation id
