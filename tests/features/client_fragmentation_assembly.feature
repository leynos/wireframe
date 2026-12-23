@client_fragmentation_assembly
Feature: Client fragmentation and message assembly
  The client can fragment oversized requests, reassemble fragmented replies,
  and assemble protocol-defined multi-frame messages under the same bounds as
  the server.

  Background:
    Given a client-fragmentation world

  Scenario: Client reassembles a fragmented reply
    Given a client-fragmentation fragmenting echo server
    And a client-fragmentation client with transport fragmentation enabled
    When the client-fragmentation client calls with a 4096 byte payload
    Then the client-fragmentation reply carries the same 4096 byte payload

  Scenario: Client assembles a protocol multi-frame reply
    Given a client-fragmentation protocol server sending a two-frame message
    And a client-fragmentation client with the test message assembler
    When the client-fragmentation client receives one message
    Then the client-fragmentation assembled body is the two-frame body

  Scenario: Client reports an abandoned assembly as a timeout
    Given a client-fragmentation protocol server sending only a first frame
    And a client-fragmentation client with a 50 millisecond assembly timeout
    When the client-fragmentation client receives one message
    Then a client-fragmentation assembly timeout error is returned

  Scenario: Client generates a header for each streamed chunk
    Given a client-fragmentation receiving server
    And a client-fragmentation client with a generated header budget of 5 bytes
    When the client-fragmentation client streams 250 bytes in 100 byte chunks with generated headers
    Then the client-fragmentation server receives 3 generated-header frames
    And each client-fragmentation generated header declares its chunk length and final flag