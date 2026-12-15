// An IDE that waits on localhost like IntelliJ in the mode “Listen to remote JVM”. It greets every
// connection with the JDWP greeting, asks for the JVM version after the answer and then lets the JVM
// go on, like IntelliJ after connecting. With `suspend=y` the JVM waits otherwise. It counts how often
// a real JVM has answered. Used by api/java.cjs and e2e/cluster.cjs.
'use strict';

const net = require('node:net');

const HANDSHAKE = 'JDWP-Handshake';
// VirtualMachine.Version: length 11, ID 1, no flags, command set 1, command 1.
const VERSION_REQUEST = Buffer.from([0, 0, 0, 11, 0, 0, 0, 1, 0, 1, 1]);
// VirtualMachine.Resume: ID 2, command set 1, command 9.
const RESUME_REQUEST = Buffer.from([0, 0, 0, 11, 0, 0, 0, 2, 0, 1, 9]);

function fakeIde(port) {
  const sockets = new Set();
  const ide = {
    /** Connections on which a JVM has named its version. */
    answered: 0,
    /** Connections open right now. */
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
  /** Drops the open connections and keeps waiting, like IntelliJ with “Auto restart”. */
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

/** A program on the port that waits for a debugger and so says nothing itself. */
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
