import { WebSocket } from 'undici'

const ws = new WebSocket('ws://127.0.0.1:8792/api/ws?ticket=smoke')
const timer = setTimeout(() => { console.log('TIMEOUT'); process.exit(1) }, 10000)
ws.onopen = () => console.log('OPEN')
ws.onmessage = (e) => { console.log('FRAME', String(e.data).slice(0, 400)); clearTimeout(timer); ws.close(); process.exit(0) }
ws.onerror = (e) => { console.log('ERROR', e.message || String(e)); clearTimeout(timer); process.exit(1) }
ws.onclose = (e) => { console.log('CLOSE', e.code, e.reason) }
