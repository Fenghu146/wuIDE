'use strict';

const fs = require('node:fs');
const path = require('node:path');

// Notices for material outside cargo-about's Rust dependency graph. Keep the
// original license files intact; only cargo-about's escaped output is decoded.
const manualNotices = [
    ['Upstream and bundled runtime attribution', 'NOTICE'],
    ['Theme licenses', 'assets/themes/LICENSES'],
    ['Icon licenses', 'assets/icons/LICENSES'],
    ['musl C library copyright (Linux remote server)', 'assets/licenses-third-party/musl.COPYRIGHT'],
    ['Notification sound license', 'assets/sounds/LICENSE'],
    ['Geist font license', 'assets/fonts/geist/OFL.txt'],
    ['Inter font license', 'assets/fonts/inter/OFL.txt'],
    ['JetBrains Mono font license', 'assets/fonts/jetbrains-mono/OFL.txt'],
    ['Agent harness third-party notice', 'crates/agent_harness/LICENSE-THIRD-PARTY'],
    ['Dictation third-party notice', 'crates/dictation/LICENSE-THIRD-PARTY'],
    ['Mermaid renderer third-party notice', 'crates/mermaid_render/LICENSE-THIRD-PARTY'],
];

const requiredBundledNotices = [
    ...['Node.js.LICENSE', 'pi-acp.LICENSE', 'pi-coding-agent.LICENSE',
        'dsh-acp.LICENSE', 'dsh-acp.dependencies.LICENSES.txt',
        'dsh-acp.additional.NOTICES.txt', 'npm-supplemental.NOTICES.txt']
        .map(name => `crates/wu/resources/agents/licenses/${name}`),
    ...['ConPTY.LICENSE', 'ConPTY.NOTICE.md', 'AMD-AGS.LICENSE', 'README.txt']
        .map(name => `crates/wu/resources/windows/licenses/${name}`),
];

function assembleNotices(repoDirectory, cargoLicensePath, outputPath) {
    const sections = [];
    for (const [title, file] of manualNotices) {
        const bytes = fs.readFileSync(path.join(repoDirectory, file));
        if (!bytes.toString('utf8').trim()) {
            throw new Error(`Required license notice is empty: ${file}`);
        }
        sections.push(Buffer.from(`# ${title}\n\n`), bytes, Buffer.from('\n\n'));
    }

    for (const file of requiredBundledNotices) {
        if (!fs.readFileSync(path.join(repoDirectory, file), 'utf8').trim()) {
            throw new Error(`Required bundled license notice is empty: ${file}`);
        }
    }

    const cargoLicenses = fs.readFileSync(cargoLicensePath, 'utf8');
    if (!cargoLicenses.trim()) {
        throw new Error('cargo-about produced no license notices');
    }
    const decoded = cargoLicenses
        .replaceAll('&quot;', '"')
        .replaceAll('&#x27;', "'")
        .replaceAll('&#x3D;', '=')
        .replaceAll('&#x60;', '`')
        .replaceAll('&lt;', '<')
        .replaceAll('&gt;', '>');
    sections.push(Buffer.from('# Rust dependency licenses\n\n'), Buffer.from(decoded));
    fs.writeFileSync(outputPath, Buffer.concat(sections));
}

if (require.main === module) {
    try {
        const [cargoLicensePath, outputPath, ...extra] = process.argv.slice(2);
        if (!cargoLicensePath || !outputPath || extra.length) {
            throw new Error('Usage: node script/licenses/assemble-notices.js <cargo-about-output> <licenses.md>');
        }
        assembleNotices(path.resolve(__dirname, '..', '..'), cargoLicensePath, outputPath);
    } catch (error) {
        console.error(error.message);
        process.exitCode = 1;
    }
}

module.exports = { assembleNotices, manualNotices };
