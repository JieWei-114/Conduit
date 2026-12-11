export type ExampleTarget = 'http' | 'grpc' | 'redis' | 'utils';

export const EXAMPLES = {
  http: { method: 'GET', url: 'https://httpbin.org/get', query: [{ key: 'hello', value: 'conduit' }] },
  grpc: { host: 'grpcb.in', port: '9000', plaintext: true },
  redis: { host: '127.0.0.1', port: '6379' },
  db: { driver: 'postgres' as const, url: 'postgres://postgres:postgres@localhost:5432/postgres', query: 'SELECT now(), version();' },
  ws: { url: 'wss://echo.websocket.org' },
  sse: { url: 'https://stream.wikimedia.org/v2/stream/recentchange' },
  utils: { template: 'hmac' },
};
