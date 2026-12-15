export type ExampleTarget = 'http' | 'grpc' | 'redis' | 'utils';

export const EXAMPLES = {
  http: { method: 'GET', url: 'https://httpbin.org/get', query: [{ key: 'hello', value: 'conduit' }] },
  grpc: { host: 'grpcb.in', port: '9000', plaintext: true },
  redis: { host: '127.0.0.1', port: '6379' },
  // one per engine: the DB panel's empty state offers the one of the driver picked
  db: {
    postgres: { driver: 'postgres' as const, url: 'postgres://postgres:postgres@localhost:5432/postgres', query: 'SELECT now(), version();' },
    mysql: { driver: 'mysql' as const, url: 'mysql://root:root@localhost:3306/mysql', query: 'SELECT NOW(), VERSION();' },
    mongodb: { driver: 'mongodb' as const, url: 'mongodb://localhost:27017/test', query: '{"command":{"buildInfo":1}}' },
    clickhouse: { driver: 'clickhouse' as const, url: 'http://default@localhost:8123/default', query: 'SELECT now(), version()' },
  },
  ws: { url: 'wss://echo.websocket.org' },
  sse: { url: 'https://stream.wikimedia.org/v2/stream/recentchange' },
  utils: { template: 'hmac' },
};
