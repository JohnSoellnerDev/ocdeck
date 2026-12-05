// Der Dienst checkout-api, wie er bei einem Entwickler auf dem Rechner liegt: ein Maven-Projekt für
// IntelliJ, der Schritt vor dem Start aus seiner Run-Konfiguration und die App selbst, gestartet mit den
// Werten der Env-Datei. Genutzt von local.cjs und e2e.cjs.
'use strict';

const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { ENV, launch, oc, parseEnv } = require('./harness.cjs');

/** Legt das Maven-Projekt mit seiner Hauptklasse an, als Git-Repository wie ein ausgecheckter Dienst. */
function createProject(dir) {
  const sources = path.join(dir, 'src/main/java/com/example/checkout');
  fs.mkdirSync(sources, { recursive: true });
  // Mit Elternprojekt: Das Modul heißt nach dem eigenen artifactId, nicht nach dem des Elternprojekts.
  fs.writeFileSync(path.join(dir, 'pom.xml'), '<project><parent><artifactId>shop</artifactId></parent><artifactId>checkout-api</artifactId></project>');
  fs.writeFileSync(
    path.join(sources, 'CheckoutApplication.java'),
    'package com.example.checkout;\n\n@SpringBootApplication\npublic class CheckoutApplication {\n  public static void main(String[] args) {}\n}\n',
  );
  execFileSync('git', ['init', '-q', dir]);
}

const unxml = (s) => s.replace(/&quot;/g, '"').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&apos;/g, "'").replace(/&amp;/g, '&');

/** Der Schritt vor dem Start aus der Run-Konfiguration „vorbereiten“: das Skript und, wie IntelliJ es ausführt. */
function prepareStep(project) {
  const xml = fs.readFileSync(path.join(project, '.run/ocdeck-checkout-api-vorbereiten.run.xml'), 'utf8');
  const script = unxml(/name="SCRIPT_TEXT" value="([^"]*)"/.exec(xml)?.[1] ?? '');
  return { script, run: () => spawnSync('/bin/sh', ['-c', script], { env: ENV, encoding: 'utf8', timeout: 120000 }) };
}

/** Legt den Quelltext der Übungs-App aus dem Cluster in `dir` ab; dieselbe App läuft auch in den Pods. */
function appSource(dir) {
  const file = path.join(dir, 'Main.java');
  fs.writeFileSync(file, oc('get', 'configmap', 'orders-api-code', '-n', 'orders-dev', '-o', 'jsonpath={.data.Main\\.java}'));
  return file;
}

/** Startet die App wie IntelliJ: die eigene Umgebung plus die Werte der Env-Datei. Der Name zeigt, wer antwortet. */
const startApp = (source, envFile) =>
  launch('App checkout-lokal', 'java', [source], { ...ENV, ...parseEnv(fs.readFileSync(envFile, 'utf8')), APP_NAME: 'checkout-lokal' });

module.exports = { createProject, prepareStep, appSource, startApp };
