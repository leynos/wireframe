Feature: Consumer-typed server preamble rejection
  A rejection callback chooses a protocol reply directly from typed reasons.

  Background:
    Given a Wireframe server with typed preamble rejection replies

  Scenario: Wrong magic closes without a reply
    When the typed preamble peer sends wrong magic
    Then the typed preamble peer receives no reply
    And the callback observes the wrong magic reason
    And the typed rejection runs once without application setup

  Scenario: Unsupported version receives reply A
    When the typed preamble peer sends an unsupported version
    Then the typed preamble peer receives reply "A"
    And the callback observes the unsupported version reason
    And the typed rejection runs once without application setup

  Scenario: Missing capability receives reply B
    When the typed preamble peer omits a required capability
    Then the typed preamble peer receives reply "B"
    And the callback observes the missing capability reason
    And the typed rejection runs once without application setup

  Scenario: A read deadline receives a typed timeout
    When the typed preamble peer waits without sending bytes
    Then the typed preamble peer receives reply "T"
    And the callback observes a typed read timeout
    And the typed rejection runs once without application setup
