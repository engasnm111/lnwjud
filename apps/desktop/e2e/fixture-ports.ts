import { createServer, type Server } from 'node:net';

async function reserveLocalPort(server: Server): Promise<number> {
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen({ host: '127.0.0.1', port: 0 }, resolve);
  });
  const address = server.address();
  if (address === null || typeof address === 'string') {
    throw new Error('Could not allocate an isolated E2E fixture port');
  }
  return address.port;
}

export default async function configureFixturePorts(): Promise<void> {
  const watcher = createServer();
  const pairing = createServer();
  try {
    // Hold both sockets until both ports are chosen so the fixtures cannot
    // collide with each other or a currently running production instance.
    process.env.LNWJUD_MCP_PORT = '0';
    process.env.LNWJUD_WATCHER_PORT = String(await reserveLocalPort(watcher));
    process.env.LNWJUD_WATCHER_PAIR_PORT = String(await reserveLocalPort(pairing));
  } finally {
    await Promise.all([watcher, pairing].map((server) => new Promise<void>((resolve, reject) => {
      if (!server.listening) { resolve(); return; }
      server.close((error) => { if (error) reject(error); else resolve(); });
    })));
  }
}
