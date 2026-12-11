'use strict';

// Offline tests for the runtime verifier. Each test uses its own fixture tree;
// no network access and no part of the real agents tree are involved.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { after, test } = require('node:test');

const { digestOfBuffer, verifyInstalledTree } = require('./agent-runtimes.js');

const temporaryDirectory = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-agent-runtimes-test-'));
const target = 'x86_64-pc-windows-msvc';

after(() => {
    fs.rmSync(temporaryDirectory, { recursive: true, force: true });
});

function createFixture(name) {
    const root = path.join(temporaryDirectory, name);
    const agentsDirectory = path.join(root, 'agents');
    const piAcpDirectory = path.join(agentsDirectory, 'node_modules', 'pi-acp');
    const codingAgentDirectory = path.join(agentsDirectory, 'node_modules', '@earendil-works', 'pi-coding-agent');
    fs.mkdirSync(piAcpDirectory, { recursive: true });
    fs.mkdirSync(codingAgentDirectory, { recursive: true });

    const nodeContent = Buffer.from('fixture node binary');
    const dshAcpContent = Buffer.from('fixture dsh-acp binary');
    const lockfileContent = Buffer.from('{"fixture":true}');
    fs.writeFileSync(path.join(agentsDirectory, 'node.exe'), nodeContent);
    fs.writeFileSync(path.join(agentsDirectory, 'dsh-acp.exe'), dshAcpContent);
    fs.writeFileSync(path.join(agentsDirectory, 'package-lock.json'), lockfileContent);
    fs.writeFileSync(path.join(piAcpDirectory, 'package.json'), '{"name":"pi-acp","version":"0.0.34"}');
    fs.writeFileSync(
        path.join(codingAgentDirectory, 'package.json'),
        '{"name":"@earendil-works/pi-coding-agent","version":"1.5.1"}',
    );

    const manifest = {
        node: {
            targets: {
                [target]: { installPath: 'node.exe', sha256: digestOfBuffer(nodeContent) },
            },
        },
        dshAcp: {
            targets: {
                [target]: { installPath: 'dsh-acp.exe', sha256: digestOfBuffer(dshAcpContent) },
            },
        },
        nodeModules: {
            version: 'fixture packages',
            lockfile: 'package-lock.json',
            lockfileSha256: digestOfBuffer(lockfileContent),
            installPath: 'node_modules',
            topLevelPackages: [
                { path: 'pi-acp', version: '0.0.34' },
                { path: '@earendil-works/pi-coding-agent', version: '1.5.1' },
            ],
        },
    };
    return { agentsDirectory, manifest };
}

test('verifier accepts a tree that matches the manifest', () => {
    const { agentsDirectory, manifest } = createFixture('happy');
    const result = verifyInstalledTree({ manifest, agentsDirectory, target });
    assert.deepEqual(result.problems, []);
    assert.equal(result.checked.length, 3);
});

test('verifier rejects a binary whose digest changed', () => {
    const { agentsDirectory, manifest } = createFixture('corrupt-binary');
    fs.writeFileSync(path.join(agentsDirectory, 'node.exe'), Buffer.from('tampered'));
    const result = verifyInstalledTree({ manifest, agentsDirectory, target });
    assert.equal(result.problems.length, 1);
    assert.match(result.problems[0], /node \(x86_64-pc-windows-msvc\).*SHA-256 mismatch/);
});

test('verifier rejects a missing binary', () => {
    const { agentsDirectory, manifest } = createFixture('missing-binary');
    fs.rmSync(path.join(agentsDirectory, 'dsh-acp.exe'));
    const result = verifyInstalledTree({ manifest, agentsDirectory, target });
    assert.equal(result.problems.length, 1);
    assert.match(result.problems[0], /dsh-acp .*missing/);
});

test('verifier rejects a changed lockfile', () => {
    const { agentsDirectory, manifest } = createFixture('corrupt-lockfile');
    fs.writeFileSync(path.join(agentsDirectory, 'package-lock.json'), '{"fixture":false}');
    const result = verifyInstalledTree({ manifest, agentsDirectory, target });
    assert.equal(result.problems.length, 1);
    assert.match(result.problems[0], /SHA-256 mismatch.*package-lock\.json/);
});

test('verifier rejects a wrong installed package version', () => {
    const { agentsDirectory, manifest } = createFixture('wrong-version');
    fs.writeFileSync(
        path.join(agentsDirectory, 'node_modules', 'pi-acp', 'package.json'),
        '{"name":"pi-acp","version":"0.0.35"}',
    );
    const result = verifyInstalledTree({ manifest, agentsDirectory, target });
    assert.equal(result.problems.length, 1);
    assert.match(result.problems[0], /pi-acp is version 0\.0\.35, expected 0\.0\.34/);
});
