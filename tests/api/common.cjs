// What several sections of api.cjs need. The API and the command line of the ocdeck under test, the
// namespaces of the practice cluster with their pods, and whether ports are open on this machine only.
'use strict';

const { spawnSync } = require('node:child_process');
const os = require('node:os');
const { BIN, CONTEXT, ENV, OC, PORTS, TOKEN, client, oc, portOpen } = require('../harness.cjs');

const PORT = PORTS.api;
const NS = 'payments-dev';
const ORDERS = 'orders-dev';
/** The Java service for read-only mode, log levels and debugging. */
const ORDERS_API = { context: CONTEXT, namespace: ORDERS, target: 'deployment/orders-api' };

const { request, api, get, whileProtected } = client(PORT);
const scope = (extra = {}) => '?' + new URLSearchParams({ context: CONTEXT, namespace: NS, ...extra });
const ordersScope = (extra = {}) => scope({ namespace: ORDERS, ...extra });

const podsOf = (app, ns = NS) =>
  oc('get', 'pods', '-n', ns, '-l', `app=${app}`, '-o', 'jsonpath={.items[*].metadata.name}').trim().split(/\s+/).filter(Boolean);

const cli = (configDir, args, port = PORT) =>
  spawnSync(BIN, ['--port', String(port), '--oc', OC, '--config-dir', configDir, ...args], {
    env: { ...ENV, OCDECK_TOKEN: TOKEN },
    encoding: 'utf8',
    timeout: 90000,
  });

const forwardsOf = async (profileId) => (await get('/forwards')).body.forwards.filter((f) => f.profile_id === profileId);

/** Which of the `ports` can be reached through a network address of this machine. ocdeck listens on 127.0.0.1 only. */
async function exposedPorts(ports) {
  const hosts = Object.values(os.networkInterfaces()).flat().filter((a) => a.family === 'IPv4' && !a.internal).map((a) => a.address);
  const exposed = [];
  for (const host of hosts) {
    for (const port of ports) if (await portOpen(port, host)) exposed.push(`${host}:${port}`);
  }
  return { exposed, checked: hosts.length };
}

module.exports = { PORT, NS, ORDERS, ORDERS_API, request, api, get, whileProtected, scope, ordersScope, podsOf, cli, forwardsOf, exposedPorts };
