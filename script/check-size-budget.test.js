'use strict';

// Offline tests for the size budget checker. Each test writes its own fixture
// tree, so no release artifact and no part of the real budget are involved.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { after, test } = require('node:test');
const { spawnSync } = require('node:child_process');

const { checkScope, collectFiles, violationsOf } = require('./check-size-budget.js');

const temporaryDirectory = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-size-budget-test-'));

after(() => {
    fs.rmSync(temporaryDirectory, { recursive: true, force: true });
});

function createFixture(name, files) {
    const root = path.join(temporaryDirectory, name);
    fs.mkdirSync(root, { recursive: true });
    for (const [fileName, size] of Object.entries(files)) {
        fs.writeFileSync(path.join(root, fileName), Buffer.alloc(size, 1));
    }
    return root;
}

const scopeBudget = {
    assets: {
        'IDE-x86_64.exe': { baseline_bytes: 1000, budget_bytes: 2000 },
        'ide-linux-x86_64.tar.gz': { baseline_bytes: 3000, budget_bytes: 4000 },
    },
    total: { baseline_bytes: 4000, budget_bytes: 6000 },
};

test('a tree within the budget has no violations', () => {
    const root = createFixture('within', { 'IDE-x86_64.exe': 1500, 'ide-linux-x86_64.tar.gz': 3500 });
    const report = checkScope({ scope: 'main', scopeBudget, sizes: collectFiles(root) });
    assert.deepEqual(violationsOf(report), []);
    assert.equal(report.total.measured, 5000);
    assert.equal(report.total.status, 'ok');
});

test('an asset over its budget is a violation', () => {
    const root = createFixture('over', { 'IDE-x86_64.exe': 2500, 'ide-linux-x86_64.tar.gz': 3900 });
    const report = checkScope({ scope: 'main', scopeBudget, sizes: collectFiles(root) });
    const violations = violationsOf(report);
    assert.equal(violations.length, 2);
    assert.match(violations[0], /IDE-x86_64.exe: over-budget/);
    assert.match(violations[1], /total: over-budget/);
});

test('a missing asset is a violation', () => {
    const root = createFixture('missing', { 'IDE-x86_64.exe': 1500 });
    const report = checkScope({ scope: 'main', scopeBudget, sizes: collectFiles(root) });
    const violations = violationsOf(report);
    assert.equal(violations.length, 1);
    assert.match(violations[0], /ide-linux-x86_64.tar.gz: missing/);
});

test('a file that is not in the budget is a violation', () => {
    const root = createFixture('unbudgeted', {
        'IDE-x86_64.exe': 1500,
        'ide-linux-x86_64.tar.gz': 3500,
        'unexpected.bin': 10,
    });
    const report = checkScope({ scope: 'main', scopeBudget, sizes: collectFiles(root) });
    const violations = violationsOf(report);
    assert.equal(violations.length, 1);
    assert.match(violations[0], /unexpected.bin: not in the size budget/);
});

test('the advisory mode keeps the build green and the required mode fails it', () => {
    const root = createFixture('modes', { 'IDE-x86_64.exe': 2500, 'ide-linux-x86_64.tar.gz': 3500 });
    const budgetPath = path.join(temporaryDirectory, 'budget.json');
    fs.writeFileSync(budgetPath, JSON.stringify({ mode: 'advisory', scopes: { main: scopeBudget } }));

    const run = (extraArguments) => {
        const output = [];
        const originalLog = console.log;
        console.log = (line) => output.push(line);
        try {
            const { main } = require('./check-size-budget.js');
            const code = main([...extraArguments, '--budget', budgetPath, 'main', root]);
            return { code, output };
        } finally {
            console.log = originalLog;
        }
    };

    const fromBudgetFile = run([]);
    assert.equal(fromBudgetFile.code, 0);
    assert.ok(fromBudgetFile.output.some((line) => line.includes('warning')));

    const advisory = run(['--mode', 'advisory']);
    assert.equal(advisory.code, 0);
    assert.ok(advisory.output.some((line) => line.includes('warning')));

    const required = run(['--mode', 'required']);
    assert.equal(required.code, 1);
    assert.ok(required.output.some((line) => line.includes('error')));
});

test('help works without positional arguments and machine-readable output stays JSON', () => {
    const command = (...args) => spawnSync(process.execPath, [path.join(__dirname, 'check-size-budget.js'), ...args], {
        encoding: 'utf8',
    });
    const help = command('--help');
    assert.equal(help.status, 0);
    assert.match(help.stdout, /Usage:/);
    const root = createFixture('json', { 'IDE-x86_64.exe': 1500, 'ide-linux-x86_64.tar.gz': 3500, 'extra.bin': 1500 });
    const budgetPath = path.join(temporaryDirectory, 'json-budget.json');
    fs.writeFileSync(budgetPath, JSON.stringify({ scopes: { main: scopeBudget } }));
    const required = command('--json', '--mode', 'required', '--budget', budgetPath, 'main', root);
    assert.equal(required.status, 1);
    const parsed = JSON.parse(required.stdout);
    assert.equal(parsed.report.total.measured, 6500);
    assert.equal(parsed.report.total.status, 'over-budget');
    assert.ok(parsed.violations.some((violation) => violation.includes('extra.bin')));
});
