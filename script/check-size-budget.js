'use strict';

// Compares the release artifacts with the size budget in script/size-budget.json.
// The release workflow runs this after it downloads the artifacts, so a build
// that grows an asset past its budget shows up in the run log before anything
// is published.
//
// Usage:
//   node script/check-size-budget.js <scope> <artifact-directory> [options]
//
// Options:
//   --budget <file>   Budget file; defaults to script/size-budget.json.
//   --mode <mode>     "advisory" reports the sizes, "required" fails on a violation.
//   --json            Print the report as JSON.
//   --help            Show this message.
//
// The mode comes from --mode, then the WU_SIZE_BUDGET_MODE environment
// variable, then the "mode" field of the budget file. It defaults to
// "advisory", which never fails the build.

const fs = require('node:fs');
const path = require('node:path');

const defaultBudgetPath = path.join(__dirname, 'size-budget.json');
const modes = ['advisory', 'required'];

function printUsage() {
    console.log('Usage: check-size-budget.js <scope> <artifact-directory> [options]');
    console.log('  --budget <file>   Budget file; defaults to script/size-budget.json.');
    console.log('  --mode <mode>     "advisory" or "required".');
    console.log('  --json            Print the report as JSON.');
    console.log('  --help            Show this message.');
}

function parseArguments(argv) {
    const options = { scope: undefined, directory: undefined, budgetPath: defaultBudgetPath, mode: undefined, json: false };
    const positional = [];
    for (let index = 0; index < argv.length; index += 1) {
        const argument = argv[index];
        if (argument === '--help') {
            options.help = true;
        } else if (argument === '--json') {
            options.json = true;
        } else if (argument === '--budget' || argument === '--mode') {
            index += 1;
            if (index >= argv.length) {
                throw new Error(`Missing value for ${argument}`);
            }
            if (argument === '--budget') {
                options.budgetPath = argv[index];
            } else {
                options.mode = argv[index];
            }
        } else if (argument.startsWith('-')) {
            throw new Error(`Unknown option: ${argument}`);
        } else {
            positional.push(argument);
        }
    }
    if (options.help) {
        return options;
    }
    if (positional.length !== 2) {
        throw new Error('A scope and an artifact directory are required.');
    }
    options.scope = positional[0];
    options.directory = positional[1];
    return options;
}

function readJson(filePath, label) {
    try {
        return JSON.parse(fs.readFileSync(filePath, 'utf8'));
    } catch (error) {
        throw new Error(`Could not read the ${label} at ${filePath}: ${error.message}`);
    }
}

function resolveMode(option, budget) {
    const mode = option || process.env.WU_SIZE_BUDGET_MODE || budget.mode || 'advisory';
    if (!modes.includes(mode)) {
        throw new Error(`Unknown size budget mode "${mode}"; use one of ${modes.join(', ')}.`);
    }
    return mode;
}

function collectFiles(directory) {
    const sizes = new Map();
    const walk = (current) => {
        for (const entry of fs.readdirSync(current, { withFileTypes: true })) {
            const entryPath = path.join(current, entry.name);
            if (entry.isDirectory()) {
                walk(entryPath);
            } else if (entry.isFile()) {
                const size = fs.statSync(entryPath).size;
                sizes.set(entry.name, (sizes.get(entry.name) || 0) + size);
            }
        }
    };
    walk(directory);
    return sizes;
}

function checkScope({ scope, scopeBudget, sizes }) {
    const assets = scopeBudget.assets || {};
    const results = [];
    for (const [name, limits] of Object.entries(assets)) {
        const measured = sizes.get(name);
        if (measured === undefined) {
            results.push({ name, measured: null, baseline: limits.baseline_bytes, budget: limits.budget_bytes, status: 'missing' });
            continue;
        }
        const status = measured > limits.budget_bytes ? 'over-budget' : 'ok';
        results.push({ name, measured, baseline: limits.baseline_bytes, budget: limits.budget_bytes, status });
    }
    const unbudgeted = [...sizes.keys()].filter((name) => !(name in assets)).sort();
    const measuredTotal = [...sizes.values()].reduce((total, size) => total + size, 0);
    const total = scopeBudget.total || {};
    const totalStatus = total.budget_bytes === undefined ? 'unknown' : measuredTotal > total.budget_bytes ? 'over-budget' : 'ok';
    return {
        scope,
        assets: results,
        unbudgeted: unbudgeted.map((name) => ({ name, measured: sizes.get(name) })),
        total: {
            measured: measuredTotal,
            baseline: total.baseline_bytes,
            budget: total.budget_bytes,
            status: totalStatus,
        },
    };
}

function formatNumber(value) {
    if (value === null || value === undefined) {
        return '-';
    }
    return String(value).replace(/\B(?=(\d{3})+(?!\d))/g, ',');
}

function formatReport(report, mode) {
    const lines = [];
    lines.push(`Size budget for the "${report.scope}" scope (${mode})`);
    lines.push('');
    const header = ['asset', 'measured', 'baseline', 'budget', 'status'];
    const rows = report.assets.map((asset) => [
        asset.name,
        formatNumber(asset.measured),
        formatNumber(asset.baseline),
        formatNumber(asset.budget),
        asset.status,
    ]);
    rows.push([
        'total',
        formatNumber(report.total.measured),
        formatNumber(report.total.baseline),
        formatNumber(report.total.budget),
        report.total.status,
    ]);
    const widths = header.map((_, column) => Math.max(header[column].length, ...rows.map((row) => row[column].length)));
    const formatRow = (row) => row.map((cell, column) => (column === row.length - 1 ? cell : cell.padEnd(widths[column]))).join('  ');
    lines.push(formatRow(header));
    lines.push(widths.map((width) => '-'.repeat(width)).join('  '));
    for (const row of rows) {
        lines.push(formatRow(row));
    }
    for (const file of report.unbudgeted) {
        lines.push(`unbudgeted: ${file.name} (${formatNumber(file.measured)} bytes)`);
    }
    return lines.join('\n');
}

function violationsOf(report) {
    const violations = report.assets
        .filter((asset) => asset.status !== 'ok')
        .map((asset) => `${asset.name}: ${asset.status} (measured ${formatNumber(asset.measured)}, budget ${formatNumber(asset.budget)})`);
    for (const file of report.unbudgeted) {
        violations.push(`${file.name}: not in the size budget (${formatNumber(file.measured)} bytes)`);
    }
    if (report.total.status === 'over-budget') {
        violations.push(`total: over-budget (measured ${formatNumber(report.total.measured)}, budget ${formatNumber(report.total.budget)})`);
    }
    return violations;
}

function main(argv) {
    const options = parseArguments(argv);
    if (options.help) {
        printUsage();
        return 0;
    }
    const budget = readJson(options.budgetPath, 'size budget');
    const mode = resolveMode(options.mode, budget);
    const scopeBudget = (budget.scopes || {})[options.scope];
    if (!scopeBudget) {
        const known = Object.keys(budget.scopes || {}).join(', ');
        throw new Error(`The size budget has no scope "${options.scope}"; known scopes: ${known}`);
    }
    if (!fs.existsSync(options.directory)) {
        throw new Error(`The artifact directory ${options.directory} does not exist.`);
    }
    const report = checkScope({ scope: options.scope, scopeBudget, sizes: collectFiles(options.directory) });
    const violations = violationsOf(report);
    if (options.json) {
        console.log(JSON.stringify({ mode, report, violations }, null, 2));
        return violations.length > 0 && mode === 'required' ? 1 : 0;
    }
    console.log(formatReport(report, mode));
    if (violations.length === 0) {
        console.log('Every asset is within its size budget.');
        return 0;
    }
    console.log('');
    for (const violation of violations) {
        console.log(`${mode === 'required' ? 'error' : 'warning'}: ${violation}`);
    }
    if (mode === 'required') {
        console.log(`${violations.length} size budget violation(s); the release is not allowed to ship them.`);
        return 1;
    }
    console.log(`${violations.length} size budget violation(s); the mode is advisory, so the build continues. Set WU_SIZE_BUDGET_MODE=required to fail on them.`);
    return 0;
}

if (require.main === module) {
    try {
        process.exitCode = main(process.argv.slice(2));
    } catch (error) {
        console.error(`error: ${error.message}`);
        process.exitCode = 2;
    }
}

module.exports = { checkScope, collectFiles, formatReport, main, resolveMode, violationsOf };
