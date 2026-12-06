// Was mehrere Abschnitte von api.cjs brauchen: die Schnittstelle und die Befehlszeile des ocdeck im Test,
// die Namespaces des Übungs-Clusters mit ihren Pods und ob Ports nur auf diesem Rechner offen sind.
'use strict';

const { spawnSync } = require('node:child_process');
const os = require('node:os');
const { BIN, CONTEXT, ENV, OC, PORTS, TOKEN, client, oc, portOpen } = require('../harness.cjs');

const PORT = PORTS.api;
const NS = 'payments-dev';
const ORDERS = 'orders-dev';
/** Der Java-Dienst für Schreibschutz, Log-Level und Debuggen. */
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

/** Welche der `ports` über eine Netzwerk-Adresse des Rechners erreichbar sind; ocdeck hört nur auf 127.0.0.1. */
async function exposedPorts(ports) {
  const hosts = Object.values(os.networkInterfaces()).flat().filter((a) => a.family === 'IPv4' && !a.internal).map((a) => a.address);
  const exposed = [];
  for (const host of hosts) {
    for (const port of ports) if (await portOpen(port, host)) exposed.push(`${host}:${port}`);
  }
  return { exposed, checked: hosts.length };
}

module.exports = { PORT, NS, ORDERS, ORDERS_API, request, api, get, whileProtected, scope, ordersScope, podsOf, cli, forwardsOf, exposedPorts };
