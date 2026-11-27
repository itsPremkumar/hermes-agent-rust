/**
 * Opt-in dev seam: point Desktop's WS and REST descriptors at an explicit
 * gateway (e.g. the Rust one) instead of the machine-owned Python gateway.
 *
 * Nothing here changes behavior unless HERMES_DESKTOP_GATEWAY_URL is set to a
 * non-empty http(s) base URL. It is deliberately dev-only: no gateway ensure,
 * spawn, or ticket mint happens for an overridden connection. The external
 * gateway is assumed to be running already and to ignore ticket validation.
 */

export const DEV_GATEWAY_URL_ENV = 'HERMES_DESKTOP_GATEWAY_URL'
/** Reuse the existing remote-route token env; the external gateway accepts `?token=`. */
export const DEV_GATEWAY_TOKEN_ENV = 'HERMES_DESKTOP_REMOTE_TOKEN'
/**
 * The external gateway ignores ticket validation. With no token env we send
 * this documented placeholder on BOTH `?token=` and the canonical
 * `hermes-gateway-ticket.<ticket>` subprotocol. It is NOT a minted grant and
 * carries no trust beyond the explicitly configured dev URL.
 */
export const DEV_GATEWAY_PLACEHOLDER_TOKEN = 'dev-external'
const DEV_GATEWAY_NATIVE_DIAL = 'dev-external'

export interface DevGatewayDescriptor {
  baseUrl: string
  wsUrl: string
  token: string
  authMode: 'token'
  mode: 'remote'
  source: 'env'
}

function normalizeBaseUrl(rawUrl: string): string {
  let parsed: URL

  try {
    parsed = new URL(rawUrl)
  } catch {
    throw new Error(`${DEV_GATEWAY_URL_ENV} must be an http(s) URL, got: ${rawUrl}`)
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error(`${DEV_GATEWAY_URL_ENV} must be http:// or https://, got ${parsed.protocol}`)
  }

  if (parsed.username || parsed.password) {
    throw new Error(`${DEV_GATEWAY_URL_ENV} must not carry credentials`)
  }

  parsed.hash = ''
  parsed.search = ''
  parsed.pathname = parsed.pathname.replace(/\/+$/, '')

  return parsed.toString().replace(/\/+$/, '')
}

/** The credential put on the wire; a documented placeholder when no token env is set. */
export function devGatewayCredential(env: NodeJS.ProcessEnv = process.env): string {
  return String(env[DEV_GATEWAY_TOKEN_ENV] ?? '').trim() || DEV_GATEWAY_PLACEHOLDER_TOKEN
}

/**
 * Canonical WS dial for the external host. `native_dial` keeps the desktop wire
 * (and the subprotocol handshake) intact; `token` is what the external gateway
 * reads, and `ticket` is what the renderer moves into its subprotocol.
 */
export function devGatewayWsUrl(baseUrl: string, credential: string): string {
  const parsed = new URL(baseUrl)
  const scheme = parsed.protocol === 'https:' ? 'wss' : 'ws'
  const prefix = parsed.pathname.replace(/\/+$/, '')
  const url = new URL(`${scheme}://${parsed.host}${prefix}/api/ws`)

  url.searchParams.set('native_dial', DEV_GATEWAY_NATIVE_DIAL)
  url.searchParams.set('token', credential)
  url.searchParams.set('ticket', credential)

  return url.toString()
}

/** The full override descriptor, or null when unset (every existing route is unchanged). */
export function devGatewayConnection(env: NodeJS.ProcessEnv = process.env): DevGatewayDescriptor | null {
  const raw = String(env[DEV_GATEWAY_URL_ENV] ?? '').trim()

  if (!raw) {
    return null
  }

  const baseUrl = normalizeBaseUrl(raw)
  const credential = devGatewayCredential(env)

  return {
    baseUrl,
    wsUrl: devGatewayWsUrl(baseUrl, credential),
    token: credential,
    authMode: 'token',
    mode: 'remote',
    source: 'env'
  }
}
