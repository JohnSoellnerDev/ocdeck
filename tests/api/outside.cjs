// Adressen außerhalb des Namespace, ein Abschnitt von api.cjs.
'use strict';

const crypto = require('node:crypto');
const net = require('node:net');
const { CONTEXT, check, httpGet, oc, ocProcesses, portOpen, until } = require('../harness.cjs');
const { api, cli, exposedPorts, forwardsOf, get } = require('./common.cjs');

/** Schickt Daten an ein Echo hinter dem Port und liefert, was zurückkommt. */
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

/** Adressen außerhalb des Namespace, erreichbar nur über einen Pod mit socat, bash oder nc. */
async function outsideAddresses({ configDir }) {
  // toolbox hat socat, runner nur bash, cache nur nc, gateway gar keine Shell.
  const EXT = 'payments-ext';
  for (const d of ['toolbox', 'runner', 'cache', 'gateway']) oc('rollout', 'status', `deploy/${d}`, '-n', EXT, '--timeout=180s');
  const partner = 'payment-api.payments-test.svc.cluster.local';
  const echoIp = oc('get', 'svc', 'echo', '-n', EXT, '-o', 'jsonpath={.spec.clusterIP}').trim();
  const gatewayIp = oc('get', 'pods', '-n', EXT, '-l', 'app=gateway', '-o', 'jsonpath={.items[0].status.podIP}').trim();
  const extInput = (forwards) => ({ name: 'Extern', context: CONTEXT, namespace: EXT, forwards, properties_file: '' });
  const row = (host, target, remote_port, local_port, property = '') => ({ host, target, remote_port, local_port, property });
  const badHost = await api('POST', '/profiles', extInput([row('10.0.0.1; id', 'deploy/toolbox', 80, 18399)]));
  const noVia = await api('POST', '/profiles', extInput([row('10.0.0.1', '', 80, 18399)]));
  check('Ungültige Adresse oder fehlender Pod wird abgelehnt', badHost.status === 400 && noVia.status === 400 && /über welchen Pod/.test(noVia.body.error.message), badHost.body?.error?.message);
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
        // Am Service gibt es diesen Port nicht: Der Verbindungsversuch bleibt ohne Antwort.
        row(echoIp, 'deploy/toolbox', 7999, E.dead),
        // Am Pod selbst ist der Port zu: Die Verbindung wird abgelehnt. Über nc zeigt sich das erst beim Zugriff,
        // über bash schon beim Start.
        row(gatewayIp, 'deploy/cache', 7999, E.refused),
        row(gatewayIp, 'deploy/runner', 7999, E.refusedEarly),
      ]),
    )
  ).body;
  check('Profil mit Adressen außerhalb wird gespeichert', ext.forwards?.[0].host === partner && ext.properties === `partner.url=http://localhost:${E.socat}`, JSON.stringify(ext).slice(0, 160));
  await api('POST', `/profiles/${ext.id}/start`);
  const extFwd = async (port) => (await forwardsOf(ext.id)).find((f) => f.forward_id === ext.forwards.find((x) => x.local_port === port).id);
  const extStates = async (ports) => Promise.all(ports.map(extFwd));
  const extUp = await until(async () => {
    const s = await extStates([E.socat, E.bash, E.nc, E.svc, E.refused]);
    return s.every((f) => f?.state === 'active') ? s : null;
  }, 45000);
  check('Forwards über socat, bash und nc werden aktiv', !!extUp, (await extStates([E.socat, E.bash, E.nc, E.svc, E.refused])).map((f) => `${f?.state}: ${f?.detail ?? ''}`).join(' | '));
  check('Der Forward nennt den Pod, über den er läuft', !!extUp && /^toolbox-/.test(extUp[0].pod) && /^runner-/.test(extUp[1].pod) && /^cache-/.test(extUp[2].pod) && /^toolbox-/.test(extUp[3].pod));
  check('Über socat im Pod antwortet die Adresse', (await httpGet(E.socat)) === 'payment-api in payments-test');
  check('Über nc im Pod ebenso', (await httpGet(E.nc)) === 'payment-api in payments-test');
  const blob = crypto.randomBytes(1 << 20);
  const viaBash = await echo(E.bash, blob);
  check('1 MB Binärdaten kommen über bash unverändert zurück', viaBash.equals(blob), `${viaBash.length} Bytes`);
  const viaSocat = await echo(E.svc, blob);
  check('Ebenso über socat', viaSocat.equals(blob), `${viaSocat.length} Bytes`);
  const parallel = await Promise.all([...Array.from({ length: 6 }, () => httpGet(E.socat)), ...Array.from({ length: 6 }, () => httpGet(E.nc))]);
  const { exposed } = await exposedPorts([E.socat, E.bash, E.nc]);
  check('Auch diese Ports sind nur auf diesem Rechner erreichbar', exposed.length === 0, exposed.join(', '));
  check('Mehrere Verbindungen gleichzeitig', parallel.every((b) => b === 'payment-api in payments-test'), parallel.filter((b) => b !== 'payment-api in payments-test').length + ' fehlgeschlagen');
  const noShell = await until(async () => {
    const f = await extFwd(E.noShell);
    return f?.state === 'failed' ? f : null;
  }, 20000);
  check('Pod ohne Shell: klare Meldung, kein endloses Wiederholen', /keine Shell/.test(noShell?.detail ?? ''), noShell?.detail);
  const dead = await until(async () => {
    const f = await extFwd(E.dead);
    return f?.state === 'reconnecting' && /nicht erreichbar/.test(f.detail ?? '') ? f : null;
  }, 30000);
  check('Nicht erreichbare Adresse wird mit Grund gemeldet', !!dead && !(await portOpen(E.dead)), dead?.detail);
  await httpGet(E.refused);
  const turnedDown = await until(async () => {
    const f = await extFwd(E.refused);
    return /kam nicht zustande/.test(f?.detail ?? '') ? f : null;
  }, 10000);
  check('Scheitert eine Verbindung im Pod, steht das am Forward', turnedDown?.state === 'active', turnedDown?.detail);
  const refusedEarly = await extFwd(E.refusedEarly);
  check('Abgelehnte Verbindung: der Grund steht schon beim Start da', refusedEarly?.state === 'reconnecting' && /nicht erreichbar: Verbindung abgelehnt/.test(refusedEarly.detail ?? ''), refusedEarly?.detail);
  const extCmds = (await get('/commands')).body.commands.map((c) => c.command);
  check(
    'Befehlsprotokoll zeigt socat im Pod und den Forward darauf',
    extCmds.some((c) => /exec -i --namespace=payments-ext pod\/toolbox-\S+ -- sh -c .*TCP-LISTEN:\d+,bind=127\.0\.0\.1/.test(c)) &&
      extCmds.some((c) => new RegExp(`port-forward --namespace=payments-ext pod/toolbox-\\S+ ${E.socat}:\\d+`).test(c)),
  );
  const extStatus = cli(configDir, ['status']);
  check('ocdeck status nennt Adresse und Pod', extStatus.stdout.includes(`${partner}:8080 über deploy/toolbox -> localhost:${E.socat}  aktiv`), extStatus.stdout.split('Extern')[1]);
  const listeners = (pod) => {
    try {
      // Je offener Verbindung läuft ein Kind mit denselben Argumenten; gezählt wird deshalb je Port.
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
  check('Wird der Pod ersetzt, läuft der Forward über den neuen', !!movedExt && movedExt.restarts >= 1, movedExt?.pod);
  await until(async () => (await extFwd(E.svc))?.state === 'active', 30000);
  const newToolbox = movedExt?.pod;
  check('Im Pod lauscht socat je Forward', listeners(newToolbox) === 2, String(listeners(newToolbox)));
  await api('POST', `/profiles/${ext.id}/stop`);
  const leftovers = () => `${listeners(newToolbox)} im Pod, ${ocProcesses(/(exec -i|port-forward) --namespace=payments-ext/)} lokal`;
  const clean = await until(() => leftovers() === '0 im Pod, 0 lokal', 8000, 300);
  check('Nach dem Stoppen bleibt weder im Pod noch lokal etwas zurück', !!clean, leftovers());
  check('Die lokalen Ports sind wieder frei', !(await portOpen(E.socat)) && !(await portOpen(E.bash)) && !(await portOpen(E.nc)));
  await api('DELETE', `/profiles/${ext.id}`);
}

module.exports = { outsideAddresses };
