import assert from 'node:assert/strict'

import { test } from 'vitest'

import { DEV_GATEWAY_PLACEHOLDER_TOKEN, DEV_GATEWAY_TOKEN_ENV, DEV_GATEWAY_URL_ENV, devGatewayConnection, devGatewayWsUrl } from './dev-gateway-override'

test('unset or blank env is a no-op', () => {
  assert.equal(devGatewayConnection({}), null)
  assert.equal(devGatewayConnection({ [DEV_GATEWAY_URL_ENV]: '   ' }), null)
})

test('explicit gateway drives both the REST baseUrl and a canonical WS dial', () => {
  const connection = devGatewayConnection({
    [DEV_GATEWAY_URL_ENV]: 'http://127.0.0.1:9123/prefix/',
    [DEV_GATEWAY_TOKEN_ENV]: 'tok-1'
  })!

  assert.equal(connection.baseUrl, 'http://127.0.0.1:9123/prefix')
  assert.equal(connection.mode, 'remote')
  assert.equal(connection.authMode, 'token')
  assert.equal(connection.token, 'tok-1')
  assert.equal(connection.wsUrl, 'ws://127.0.0.1:9123/prefix/api/ws?native_dial=dev-external&token=tok-1&ticket=tok-1')
})

test('https becomes wss and uses a documented placeholder when no token env is set', () => {
  const connection = devGatewayConnection({ [DEV_GATEWAY_URL_ENV]: 'https://rust.example/' })!
  const url = new URL(connection.wsUrl)

  assert.equal(connection.baseUrl, 'https://rust.example')
  assert.equal(connection.token, DEV_GATEWAY_PLACEHOLDER_TOKEN)
  assert.equal(url.protocol, 'wss:')
  assert.equal(url.searchParams.get('native_dial'), 'dev-external')
  assert.equal(url.searchParams.get('token'), DEV_GATEWAY_PLACEHOLDER_TOKEN)
  assert.equal(url.searchParams.get('ticket'), DEV_GATEWAY_PLACEHOLDER_TOKEN)
})

test('the renderer canonical wire survives: native_dial + a ticket to move into a subprotocol', () => {
  const url = new URL(devGatewayWsUrl('http://host:9', 't'))

  assert.ok(url.searchParams.has('native_dial'))
  assert.equal(url.searchParams.get('ticket'), 't')
  assert.equal(url.searchParams.get('token'), 't')
})

test('a malformed override fails closed instead of silently dialing elsewhere', () => {
  assert.throws(() => devGatewayConnection({ [DEV_GATEWAY_URL_ENV]: 'ftp://host' }), /must be http/)
  assert.throws(() => devGatewayConnection({ [DEV_GATEWAY_URL_ENV]: 'http://u:p@host' }), /must not carry credentials/)
})
