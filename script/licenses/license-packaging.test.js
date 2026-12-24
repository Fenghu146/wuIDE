'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { test } = require('node:test');

const repo = path.resolve(__dirname, '..', '..');

test('Unix and PowerShell license wrappers default to strict locked reports', () => {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-license-wrappers-'));
    try {
        const fake = path.join(tmp, 'cargo');
        fs.writeFileSync(fake, `#!/usr/bin/env node
const fs = require('node:fs');
const args = process.argv.slice(2);
if (args.includes('--version')) { console.log('cargo-about 0.8.2'); process.exit(0); }
if (process.env.FAIL_FAKE_CARGO) process.exit(42);
if (!args.includes('--locked') || !args.includes('--workspace')) process.exit(43);
if (args.includes('--fail') === Boolean(process.env.ALLOW_MISSING_LICENSES)) process.exit(44);
const output = 'Mock license &lt;holder&gt;\\n';
const out = args.indexOf('-o');
if (out >= 0) fs.writeFileSync(args[out + 1], output);
else process.stdout.write(output);
`, { mode: 0o755 });
        const env = { ...process.env, PATH: tmp + path.delimiter + process.env.PATH };
        delete env.ALLOW_MISSING_LICENSES;
        const wrappers = [
            ['bash', ['script/generate-licenses']],
            ['pwsh', ['-NoProfile', '-File', 'script/generate-licenses.ps1']],
        ];
        const reports = [];
        for (const [command, args] of wrappers) {
            const file = path.join(tmp, command + '.md');
            const run = extra => spawnSync(command, [...args, file],
                { cwd: repo, env: { ...env, ...extra }, encoding: 'utf8' });
            const strict = run({});
            assert.equal(strict.status, 0, strict.stderr + strict.stdout + strict.error);
            const report = fs.readFileSync(file);
            reports.push(report);
            const lenient = run({ ALLOW_MISSING_LICENSES: '1' });
            assert.equal(lenient.status, 0, lenient.stderr + lenient.stdout);
            const failed = run({ FAIL_FAKE_CARGO: '1' });
            assert.notEqual(failed.status, 0);
            assert.deepEqual(fs.readFileSync(file), report);
        }
        assert.deepEqual(reports[0], reports[1]);
    } finally {
        fs.rmSync(tmp, { recursive: true, force: true });
    }
});

test('Windows node_modules pruning preserves legal notices and their directories', () => {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-license-prune-'));
    try {
        const protectedFiles = ['pkg/LICENSE.md', 'pkg/LICENCE.md', 'pkg/README.md',
            'pkg/NOTICE', 'pkg/COPYRIGHT', 'pkg/docs/legal/THIRD_PARTY_NOTICES.txt',
            'pkg/tests/AUTHORS'];
        const prunableFiles = ['pkg/junk.md', 'pkg/main.js.map', 'pkg/test/junk.js',
            'pkg/types.d.mts'];
        for (const file of [...protectedFiles, ...prunableFiles]) {
            const destination = path.join(tmp, file);
            fs.mkdirSync(path.dirname(destination), { recursive: true });
            fs.writeFileSync(destination, file);
        }
        const result = spawnSync('pwsh', ['-NoProfile', '-Command',
            '. ./script/lib/prune-node-modules.ps1; Remove-PrunableNodeModules -Directory $env:PRUNE_FIXTURE'],
            { cwd: repo, env: { ...process.env, PRUNE_FIXTURE: tmp }, encoding: 'utf8' });
        assert.equal(result.status, 0, result.stderr + result.stdout + result.error);
        for (const file of protectedFiles) assert.equal(fs.readFileSync(path.join(tmp, file), 'utf8'), file);
        for (const file of prunableFiles) assert.equal(fs.existsSync(path.join(tmp, file)), false, file);
    } finally {
        fs.rmSync(tmp, { recursive: true, force: true });
    }
});
