'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { assembleNotices, manualNotices } = require('./assemble-notices.js');

test('combines every original notice with the generated Rust notices', () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-license-fixture-'));
    try {
        const repo = path.resolve(__dirname, '..', '..');
        const cargo = path.join(directory, 'cargo-about.txt');
        const output = path.join(directory, 'licenses.md');
        fs.writeFileSync(cargo, 'Cargo copyright &lt;owner&gt;\n');
        assembleNotices(repo, cargo, output);
        const contents = fs.readFileSync(output);
        for (const [title, filename] of manualNotices) {
            assert.ok(contents.includes(Buffer.from(`# ${title}\n\n`)));
            assert.ok(contents.includes(fs.readFileSync(path.join(repo, filename))), filename);
        }
        assert.ok(contents.includes(Buffer.from('Cargo copyright <owner>')));
    } finally {
        fs.rmSync(directory, { recursive: true, force: true });
    }
});

test('missing notices or empty cargo output never replace the existing report', () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-license-fixture-'));
    try {
        const output = path.join(directory, 'licenses.md');
        const cargo = path.join(directory, 'cargo-about.txt');
        fs.writeFileSync(output, 'previous report');
        fs.writeFileSync(cargo, '');
        assert.throws(() => assembleNotices(directory, cargo, output), /ENOENT/);
        const repo = path.resolve(__dirname, '..', '..');
        assert.throws(() => assembleNotices(repo, cargo, output), /no license notices/);
        assert.equal(fs.readFileSync(output, 'utf8'), 'previous report');
    } finally {
        fs.rmSync(directory, { recursive: true, force: true });
    }
});
