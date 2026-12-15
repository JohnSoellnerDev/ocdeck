// Addresses outside the namespace, a section of api.cjs.
'use strict';

const crypto = require('node:crypto');
const net = require('node:net');
const { CONTEXT, check, httpGet, oc, ocProcesses, portOpen, until } = require('../harness.cjs');
const { api, cli, exposedPorts, forwardsOf, get } = require('./common.cjs');

/** Sends data to an echo behind the port and returns what comes back. */
function echo(port, data, timeoutMs = 15000) {
  return new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port });
    const chunks = [];
    let size = 0;
    const done = () => (s.destroy(), resolve(Buffer.concat(chunks)));
    s.setTimeout(timeoutMs, done);
    s.on('connect', () => s.write(data));
    s.on('data', (d) => {
      chunks.push(d);
      size += d.length;
      if (size >= data.length) done();
    });
    s.on('error', done);
    s.on('end', done);
  });
}

/** Addresses outside the namespace, reachable only through a pod with socat, bash or nc. */
async function outsideAddresses({ configDir }) {
  // toolbox has socat, runner only bash, cache only nc, gateway no shell at all.
  const EXT = 'payments-ext';
  for (const d of ['toolbox', 'runner', 'cache', 'gateway']) oc('rollout', 'status', `deploy/${d}`, '-n', EXT, '--timeout=180s');
  const partner = 'payment-api.payments-test.svc.cluster.local';
  const echoIp = oc('get', 'svc', 'echo', '-n', EXT, '-o', 'jsonpath={.spec.clusterIP}').trim();
  const gatewayIp = oc('get', 'pods', '-n', EXT, '-l', 'app=gateway', '-o', 'jsonpath={.items[0].status.podIP}').trim();
  const extInput = (forwards) => ({ name: 'External', context: CONTEXT, namespace: EXT, forwards, properties_file: '' });
  const row = (host, target, remote_port, local_port, property = '') => ({ host, target, remote_port, local_port, property });
  const badHost = await api('POST', '/profiles', extInput([row('10.0.0.1; id', 'deploy/toolbox', 80, 18399)]));
  const noVia = await api('POST', '/profiles', extInput([row('10.0.0.1', '', 80, 18399)]));
  check('An invalid address or a missing pod is refused', badHost.status === 400 && noVia.status === 400 && /which pod/.test(noVia.body.error.message), badHost.body?.error?.message);
  const E = { socat: 18311, bash: 18312, nc: 18313, svc: 18314, noShell: 18315, dead: 18316, refused: 18317, refusedEarly: 18318 };
  const ext = (
    await api(
      'POST',
      '/profiles',
      extInput([
        row(partner, 'deploy/toolbox', 8080, E.socat, 'partner.url=http://localhost:{port}'),
        row(echoIp, 'deploy/runner', 7000, E.bash),
        row(partner, 'deploy/cache', 8080, E.nc),
        row(echoIp, 'svc/echo', 7000, E.svc),
        row(echoIp, 'deploy/gateway', 7000, E.noShell),
        // The Service has no such port, so the connection attempt gets no answer.
        row(echoIp, 'deploy/toolbox', 7999, E.dead),
        // The port is closed on the pod itself, so the connection is refused. Through nc that shows only on
        // access, through bash already at the start.
        row(gatewayIp, 'deploy/cache', 7999, E.refused),
        row(gatewayIp, 'deploy/runner', 7999, E.refusedEarly),
      ]),
    )
  ).body;
  check('A profile with addresses outside is saved', ext.forwards?.[0].host === partner && ext.properties === `partner.url=http://localhost:${E.socat}`, JSON.stringify(ext).slice(0, 160));
  await api('POST', `/profiles/${ext.id}/start`);
  const extFwd = async (port) => (await forwardsOf(ext.id)).find((f) => f.forward_id === ext.forwards.find((x) => x.local_port === port).id);
  const extStates = async (ports) => Promise.all(ports.map(extFwd));
  const extUp = await until(async () => {
    const s = await extStates([E.socat, E.bash, E.nc, E.svc, E.refused]);
    return s.every((f) => f?.state === 'active') ? s : null;
  }, 45000);
  check('Forwards through socat, bash and nc become active', !!extUp, (await extStates([E.socat, E.bash, E.nc, E.svc, E.refused])).map((f) => `${f?.state}: ${f?.detail ?? ''}`).join(' | '));
  check('The forward names the pod it runs through', !!extUp && /^toolbox-/.test(extUp[0].pod) && /^runner-/.test(extUp[1].pod) && /^cache-/.test(extUp[2].pod) && /^toolbox-/.test(extUp[3].pod));
  check('The address answers through socat in the pod', (await httpGet(E.socat)) === 'payment-api in payments-test');
  check('Likewise through nc in the pod', (await httpGet(E.nc)) === 'payment-api in payments-test');
  const blob = crypto.randomBytes(1 << 20);
  const viaBash = await echo(E.bash, blob);
  check('1 MB of binary data comes back unchanged through bash', viaBash.equals(blob), `${viaBash.length} bytes`);
  const viaSocat = await echo(E.svc, blob);
  check('Likewise through socat', viaSocat.equals(blob), `${viaSocat.length} bytes`);
  const parallel = await Promise.all([...Array.from({ length: 6 }, () => httpGet(E.socat)), ...Array.from({ length: 6 }, () => httpGet(E.nc))]);
  const { exposed } = await exposedPorts([E.socat, E.bash, E.nc]);
  check('These ports too can be reached on this machine only', exposed.length === 0, exposed.join(', '));
  check('Several connections at once', parallel.every((b) => b === 'payment-api in payments-test'), parallel.filter((b) => b !== 'payment-api in payments-test').length + ' failed');
  const noShell = await until(async () => {
    const f = await extFwd(E.noShell);
    return f?.state === 'failed' ? f : null;
  }, 20000);
  check('Pod without a shell: a clear message, no endless retries', /has no shell/.test(noShell?.detail ?? ''), noShell?.detail);
  const dead = await until(async () => {
    const f = await extFwd(E.dead);
    return f?.state === 'reconnecting' && /can't be reached/.test(f.detail ?? '') ? f : null;
  }, 30000);
  check('An address that can\'t be reached is reported with the reason', !!dead && !(await portOpen(E.dead)), dead?.detail);
  await httpGet(E.refused);
  const turnedDown = await until(async () => {
    const f = await extFwd(E.refused);
    return /connection failed/.test(f?.detail ?? '') ? f : null;
  }, 10000);
  check('If a connection fails in the pod, the forward shows it', turnedDown?.state === 'active', turnedDown?.detail);
  const refusedEarly = await extFwd(E.refusedEarly);
  check('Refused connection: the reason shows at the start already', refusedEarly?.state === 'reconnecting' && /can't be reached from \S+ \(connection refused\)/.test(refusedEarly.detail ?? ''), refusedEarly?.detail);
  const extCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check(
    'The command log shows socat in the pod and the forward to it',
    extCmds.some((c) => /exec -i --namespace=payments-ext pod\/toolbox-\S+ -- sh -c .*TCP-LISTEN:\d+,bind=127\.0\.0\.1/.test(c)) &&
      extCmds.some((c) => new RegExp(`port-forward --namespace=payments-ext pod/toolbox-\\S+ ${E.socat}:\\d+`).test(c)),
  );
  const extStatus = cli(configDir, ['status']);
  check('ocdeck status names the address and the pod', extStatus.stdout.includes(`${partner}:8080 via deploy/toolbox -> localhost:${E.socat}  active`), extStatus.stdout.split('External')[1]);
  const listeners = (pod) => {
    try {
      // Each open connection runs a child with the same arguments, so the count is per port.
      const ports = oc('exec', '-n', EXT, pod, '--', 'ps', '-o', 'args').split('\n').map((l) => l.trim().match(/^socat TCP-LISTEN:(\d+),bind=127\.0\.0\.1/)?.[1]);
      return new Set(ports.filter(Boolean)).size;
    } catch {
      return -1;
    }
  };
  const oldToolbox = extUp?.[0].pod;
  oc('delete', 'pod', oldToolbox, '-n', EXT, '--wait=false');
  const movedExt = await until(async () => {
    const f = await extFwd(E.socat);
    return f?.state === 'active' && f.pod !== oldToolbox && (await httpGet(E.socat)) === 'payment-api in payments-test' ? f : null;
  }, 60000, 500);
  check('If the pod is replaced, the forward runs through the new one', !!movedExt && movedExt.restarts >= 1, movedExt?.pod);
  await until(async () => (await extFwd(E.svc))?.state === 'active', 30000);
  const newToolbox = movedExt?.pod;
  check('socat listens in the pod once per forward', listeners(newToolbox) === 2, String(listeners(newToolbox)));
  await api('POST', `/profiles/${ext.id}/stop`);
  const leftovers = () => `${listeners(newToolbox)} in the pod, ${ocProcesses(/(exec -i|port-forward) --namespace=payments-ext/)} local`;
  const clean = await until(() => leftovers() === '0 in the pod, 0 local', 8000, 300);
  check('After stopping nothing is left in the pod or locally', !!clean, leftovers());
  check('The local ports are free again', !(await portOpen(E.socat)) && !(await portOpen(E.bash)) && !(await portOpen(E.nc)));
  await api('DELETE', `/profiles/${ext.id}`);
}

module.exports = { outsideAddresses };
