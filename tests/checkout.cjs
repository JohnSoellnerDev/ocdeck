// The service checkout-api as it sits on a developer's machine. A Maven project for IntelliJ, the step
// before the start from its run configuration, and the app itself, started with the values of the env
// file. Plus what the cluster sees of it, that is who answers a request to the Service and whether
// ocdeck is redirecting it right now. Used by local.cjs and e2e/local.cjs.
'use strict';

const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { ENV, OC, launch, oc, parseEnv } = require('./harness.cjs');

const NS = 'orders-dev';

/** Creates the Maven project with its main class, as a Git repository like a checked-out service. */
function createProject(dir) {
  const sources = path.join(dir, 'src/main/java/com/example/checkout');
  fs.mkdirSync(sources, { recursive: true });
  // With a parent project. The module is named after its own artifactId, not the parent's.
  fs.writeFileSync(path.join(dir, 'pom.xml'), '<project><parent><artifactId>shop</artifactId></parent><artifactId>checkout-api</artifactId></project>');
  fs.writeFileSync(
    path.join(sources, 'CheckoutApplication.java'),
    'package com.example.checkout;\n\n@SpringBootApplication\npublic class CheckoutApplication {\n  public static void main(String[] args) {}\n}\n',
  );
  execFileSync('git', ['init', '-q', dir]);
}

const unxml = (s) => s.replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&apos;/g, "'").replace(/&amp;/g, '&');

/** The step before the start from the run configuration “prepare”. The script and how IntelliJ runs it. */
function prepareStep(project) {
  const xml = fs.readFileSync(path.join(project, '.run/ocdeck-checkout-api-prepare.run.xml'), 'utf8');
  const script = unxml(/name="SCRIPT_TEXT" value="([^"]*)"/.exec(xml)?.[1] ?? '');
  return { script, run: () => spawnSync('/bin/sh', ['-c', script], { env: ENV, encoding: 'utf8', timeout: 120000 }) };
}

/** Puts the source of the demo app from the cluster into `dir`. The same app runs in the pods too. */
function appSource(dir) {
  const file = path.join(dir, 'Main.java');
  fs.writeFileSync(file, oc('get', 'configmap', 'orders-api-code', '-n', NS, '-o', 'jsonpath={.data.Main\\.java}'));
  return file;
}

/** Starts the app like IntelliJ does, with the own environment plus the values of the env file. The name shows who answers. */
const startApp = (source, envFile) =>
  launch('App checkout-local', 'java', [source], { ...ENV, ...parseEnv(fs.readFileSync(envFile, 'utf8')), APP_NAME: 'checkout-local' });

/**
 * A request to the Service checkout-api from another pod in the cluster. Returns the trimmed answer
 * or, if none came, the error.
 */
function fromCluster(route = '/') {
  const r = spawnSync(OC, ['exec', '-n', NS, 'deploy/shipping-api', '--', 'wget', '-qO-', '-T', '5', `http://checkout-api:8080${route}`], { env: ENV, encoding: 'utf8' });
  return r.status === 0 ? { answer: r.stdout.trim(), error: null } : { answer: null, error: `Exit ${r.status}: ${(r.stderr || r.stdout).trim()}` };
}

/** What ocdeck noted on the deployment `name` while it redirects it. Otherwise undefined. */
const localMark = (name) => JSON.parse(oc('get', `deploy/${name}`, '-n', NS, '-o', 'json')).metadata.annotations?.['ocdeck/local-before'];

module.exports = { createProject, prepareStep, appSource, startApp, fromCluster, localMark };
