// Eine IDE, die wie IntelliJ im Modus „Listen to remote JVM“ auf localhost wartet. Sie grüßt jede
// Verbindung mit dem JDWP-Gruß, fragt nach der Antwort die Version der JVM ab und lässt sie dann
// weiterlaufen, wie IntelliJ nach dem Verbinden: Mit `suspend=y` wartet die JVM sonst. Sie zählt,
// wie oft eine echte JVM geantwortet hat. Genutzt von api/java.cjs und e2e/cluster.cjs.
'use strict';

const net = require('node:net');

const HANDSHAKE = 'JDWP-Handshake';
// VirtualMachine.Version: Länge 11, Kennung 1, keine Flags, Befehlssatz 1, Befehl 1.
const VERSION_REQUEST = Buffer.from([0, 0, 0, 11, 0, 0, 0, 1, 0, 1, 1]);
// VirtualMachine.Resume: Kennung 2, Befehlssatz 1, Befehl 9.
const RESUME_REQUEST = Buffer.from([0, 0, 0, 11, 0, 0, 0, 2, 0, 1, 9]);

function fakeIde(port) {
  const sockets = new Set();
  const ide = {
    /** Verbindungen, über die eine JVM ihre Version genannt hat. */
    answered: 0,
    /** Gerade offene Verbindungen. */
    get open() {
      return sockets.size;
    },
  };
  const server = net.createServer((socket) => {
    sockets.add(socket);
    let received = Buffer.alloc(0);
    let asked = false;
    let counted = false;
    socket.write(HANDSHAKE);
    socket.on('data', (chunk) => {
      received = Buffer.concat([received, chunk]);
      if (!asked && received.length >= HANDSHAKE.length) {
        if (received.subarray(0, HANDSHAKE.length).toString('latin1') !== HANDSHAKE) return socket.destroy();
        asked = true;
        socket.write(Buffer.concat([VERSION_REQUEST, RESUME_REQUEST]));
      }
      if (asked && !counted && received.toString('latin1').includes('Java Debug Wire Protocol')) {
        counted = true;
        ide.answered++;
      }
    });
    socket.on('error', () => {});
    socket.on('close', () => sockets.delete(socket));
  });
  ide.ready = new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', resolve);
  });
  /** Trennt die offenen Verbindungen und wartet weiter, wie IntelliJ mit „Auto restart“. */
  ide.drop = () => {
    for (const s of sockets) s.destroy();
  };
  ide.close = () =>
    new Promise((resolve) => {
      for (const s of sockets) s.destroy();
      server.close(() => resolve());
    });
  return ide;
}

/** Ein Programm auf dem Port, das auf einen Debugger wartet und deshalb selbst nichts sagt. */
function silentListener(port) {
  const sockets = new Set();
  const server = net.createServer((socket) => {
    sockets.add(socket);
    socket.on('error', () => {});
    socket.on('close', () => sockets.delete(socket));
  });
  return {
    ready: new Promise((resolve) => server.listen(port, '127.0.0.1', resolve)),
    close: () =>
      new Promise((resolve) => {
        for (const s of sockets) s.destroy();
        server.close(() => resolve());
      }),
  };
}

module.exports = { fakeIde, silentListener };
