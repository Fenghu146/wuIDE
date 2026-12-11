'use strict';

// Fetches and verifies the agent runtimes declared in RUNTIMES.json. This is
// shared by the shell and PowerShell bundle scripts so both platforms check the
// same digests. Nothing is installed until its digest has been checked.

const crypto = require('node:crypto');
const childProcess = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const repositoryRoot = path.resolve(__dirname, '..');
const defaultManifestPath = path.join(repositoryRoot, 'crates', 'wu', 'resources', 'agents', 'RUNTIMES.json');
const defaultAgentsDirectory = path.join(repositoryRoot, 'crates', 'wu', 'resources', 'agents');

function digestOfBuffer(buffer) {
    return crypto.createHash('sha256').update(buffer).digest('hex');
}

function digestOfFile(filePath) {
    return digestOfBuffer(fs.readFileSync(filePath));
}

function readJson(filePath, label) {
    try {
        return JSON.parse(fs.readFileSync(filePath, 'utf8'));
    } catch (error) {
        throw new Error(`Could not read ${label} at ${filePath}: ${error.message}`);
    }
}

function hostTarget() {
    const key = `${process.platform}-${process.arch}`;
    const knownTargets = {
        'win32-x64': 'x86_64-pc-windows-msvc',
        'win32-arm64': 'aarch64-pc-windows-msvc',
        'darwin-x64': 'x86_64-apple-darwin',
        'darwin-arm64': 'aarch64-apple-darwin',
        'linux-x64': 'x86_64-unknown-linux-gnu',
        'linux-arm64': 'aarch64-unknown-linux-gnu',
    };
    const target = knownTargets[key];
    if (!target) {
        throw new Error(`Cannot infer the runtime target for ${key}; pass --target explicitly.`);
    }
    return target;
}

function resolveTarget(requestedTarget, manifest) {
    const aliases = manifest.aliases || {};
    const target = aliases[requestedTarget] || requestedTarget;
    if (!manifest.node.targets[target] || !manifest.dshAcp.targets[target]) {
        throw new Error(`No runtime entry for target ${requestedTarget} in the manifest.`);
    }
    return target;
}

function parseArguments(argv) {
    const command = argv[0];
    const options = {};
    for (let index = 1; index < argv.length; index += 1) {
        const argument = argv[index];
        if (argument === '--help') {
            options.help = true;
        } else if (argument === '--target' || argument === '--agents-dir' || argument === '--cache-dir') {
            index += 1;
            if (index >= argv.length) {
                throw new Error(`Missing value for ${argument}`);
            }
            const value = argv[index];
            if (argument === '--target') {
                options.target = value;
            } else if (argument === '--agents-dir') {
                options.agentsDirectory = value;
            } else {
                options.cacheDirectory = value;
            }
        } else {
            throw new Error(`Unknown option: ${argument}`);
        }
    }
    return { command, options };
}

function printUsage() {
    console.log('Usage: agent-runtimes.js <fetch|verify> [options]');
    console.log('  --target <triple>      Rust target triple (defaults to the host).');
    console.log('  --agents-dir <dir>     Runtime tree to verify or populate.');
    console.log('  --cache-dir <dir>      Download cache; defaults to $WU_RUNTIME_CACHE_DIR or the temp directory.');
    console.log('  --help                 Show this message.');
}

function checkBinary({ label, descriptor, agentsDirectory, problems, checked }) {
    const filePath = path.join(agentsDirectory, descriptor.installPath);
    const expectedDigest = descriptor.sha256;
    if (!expectedDigest) {
        problems.push(`${label}: the manifest has no SHA-256 for ${descriptor.installPath}`);
        return;
    }
    if (!fs.existsSync(filePath)) {
        problems.push(`${label}: missing ${filePath}`);
        return;
    }
    const actualDigest = digestOfFile(filePath);
    if (actualDigest !== expectedDigest) {
        problems.push(`${label}: SHA-256 mismatch for ${filePath}: expected ${expectedDigest}, got ${actualDigest}`);
        return;
    }
    checked.push(`${label}: ${descriptor.installPath}`);
}

function checkNodeModules({ manifest, agentsDirectory, problems, checked }) {
    const descriptor = manifest.nodeModules;
    const lockfilePath = path.join(agentsDirectory, descriptor.lockfile);
    if (!fs.existsSync(lockfilePath)) {
        problems.push(`node_modules: missing ${lockfilePath}`);
    } else {
        const actualDigest = digestOfFile(lockfilePath);
        if (actualDigest !== descriptor.lockfileSha256) {
            problems.push(`node_modules: SHA-256 mismatch for ${lockfilePath}: expected ${descriptor.lockfileSha256}, got ${actualDigest}`);
        }
    }

    const modulesDirectory = path.join(agentsDirectory, descriptor.installPath);
    if (!fs.existsSync(modulesDirectory) || !fs.statSync(modulesDirectory).isDirectory()) {
        problems.push(`node_modules: missing ${modulesDirectory}`);
        return;
    }
    for (const entry of descriptor.topLevelPackages) {
        const packageManifestPath = path.join(modulesDirectory, entry.path, 'package.json');
        if (!fs.existsSync(packageManifestPath)) {
            problems.push(`node_modules: missing ${packageManifestPath}`);
            continue;
        }
        let installed;
        try {
            installed = readJson(packageManifestPath, `installed package manifest ${packageManifestPath}`);
        } catch (error) {
            problems.push(`node_modules: ${packageManifestPath}: ${error.message}`);
            continue;
        }
        if (installed.version !== entry.version) {
            problems.push(`node_modules: ${entry.path} is version ${installed.version}, expected ${entry.version}`);
        }
    }
    checked.push(`node_modules: ${descriptor.installPath} (${descriptor.version})`);
}

function verifyInstalledTree({ manifest, agentsDirectory, target }) {
    const problems = [];
    const checked = [];
    checkBinary({
        label: `node (${target})`,
        descriptor: manifest.node.targets[target],
        agentsDirectory,
        problems,
        checked,
    });
    checkBinary({
        label: `dsh-acp (${target})`,
        descriptor: manifest.dshAcp.targets[target],
        agentsDirectory,
        problems,
        checked,
    });
    checkNodeModules({ manifest, agentsDirectory, problems, checked });
    return { problems, checked };
}

async function downloadToFile(url, destination, expectedDigest, label) {
    if (fs.existsSync(destination) && digestOfFile(destination) === expectedDigest) {
        console.log(`Using cached ${label}`);
        return destination;
    }
    if (typeof globalThis.fetch !== 'function') {
        throw new Error('Node 18 or newer is required to download agent runtimes.');
    }
    console.log(`Fetching ${url}`);
    const response = await globalThis.fetch(url);
    if (!response.ok) {
        throw new Error(`Could not fetch ${url}: HTTP ${response.status}`);
    }
    const buffer = Buffer.from(await response.arrayBuffer());
    const actualDigest = digestOfBuffer(buffer);
    if (actualDigest !== expectedDigest) {
        throw new Error(`SHA-256 mismatch for ${url}: expected ${expectedDigest}, got ${actualDigest}`);
    }
    fs.mkdirSync(path.dirname(destination), { recursive: true });
    const temporaryFile = `${destination}.part`;
    fs.writeFileSync(temporaryFile, buffer);
    fs.renameSync(temporaryFile, destination);
    return destination;
}

function extractMember(archivePath, memberPath, extractionDirectory) {
    fs.mkdirSync(extractionDirectory, { recursive: true });
    const result = childProcess.spawnSync(
        'tar',
        ['-xzf', archivePath, '-C', extractionDirectory, memberPath],
        { encoding: 'utf8' },
    );
    if (result.error) {
        throw new Error(`Could not run tar to extract ${memberPath}: ${result.error.message}`);
    }
    if (result.status !== 0) {
        throw new Error(`tar failed to extract ${memberPath}: ${result.stderr.trim()}`);
    }
}

function installBinary(sourceFile, destinationPath) {
    fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
    const temporaryFile = `${destinationPath}.part`;
    fs.copyFileSync(sourceFile, temporaryFile);
    if (process.platform !== 'win32') {
        fs.chmodSync(temporaryFile, 0o755);
    }
    fs.renameSync(temporaryFile, destinationPath);
    console.log(`Installed ${destinationPath}`);
}

async function fetchBinary({ label, descriptor, agentsDirectory, cacheDirectory }) {
    const cacheDirectoryForRuntime = path.join(cacheDirectory, label, descriptor.sha256);
    fs.mkdirSync(cacheDirectoryForRuntime, { recursive: true });
    const archivePath = path.join(cacheDirectoryForRuntime, 'download');
    const archiveDigest = descriptor.archiveSha256 || descriptor.sha256;
    await downloadToFile(descriptor.url, archivePath, archiveDigest, label);

    let verifiedFile = archivePath;
    if (descriptor.format === 'tar-gz') {
        const extractionDirectory = path.join(cacheDirectoryForRuntime, 'extracted');
        extractMember(archivePath, descriptor.innerPath, extractionDirectory);
        verifiedFile = path.join(extractionDirectory, descriptor.innerPath);
        if (!fs.existsSync(verifiedFile)) {
            throw new Error(`Archive for ${label} did not contain ${descriptor.innerPath}`);
        }
        const innerDigest = digestOfFile(verifiedFile);
        if (innerDigest !== descriptor.sha256) {
            throw new Error(`SHA-256 mismatch for ${descriptor.innerPath}: expected ${descriptor.sha256}, got ${innerDigest}`);
        }
    }

    installBinary(verifiedFile, path.join(agentsDirectory, descriptor.installPath));
}

async function fetchNodeModules({ manifest, agentsDirectory, cacheDirectory }) {
    const descriptor = manifest.nodeModules;
    const lockfilePath = path.join(agentsDirectory, descriptor.lockfile);
    if (!fs.existsSync(lockfilePath)) {
        throw new Error(`Missing ${lockfilePath}; the runtime tree cannot be reproduced.`);
    }
    const actualLockfileDigest = digestOfFile(lockfilePath);
    if (actualLockfileDigest !== descriptor.lockfileSha256) {
        throw new Error(`SHA-256 mismatch for ${lockfilePath}: expected ${descriptor.lockfileSha256}, got ${actualLockfileDigest}`);
    }

    const workDirectory = path.join(cacheDirectory, 'node_modules', actualLockfileDigest);
    const installedDirectory = path.join(workDirectory, 'node_modules');
    const problems = [];
    if (!fs.existsSync(installedDirectory)) {
        fs.mkdirSync(workDirectory, { recursive: true });
        fs.copyFileSync(path.join(agentsDirectory, 'package.json'), path.join(workDirectory, 'package.json'));
        fs.copyFileSync(lockfilePath, path.join(workDirectory, descriptor.lockfile));
        console.log(`Installing ${descriptor.version} into ${workDirectory}`);
        const isWindows = process.platform === 'win32';
        const npmCommand = isWindows ? 'npm.cmd ci --ignore-scripts --no-audit --no-fund' : 'npm';
        const npmArguments = isWindows ? [] : ['ci', '--ignore-scripts', '--no-audit', '--no-fund'];
        const result = childProcess.spawnSync(
            npmCommand,
            npmArguments,
            {
                cwd: workDirectory,
                env: { ...process.env, npm_config_cache: path.join(cacheDirectory, 'npm-cache') },
                stdio: 'inherit',
                shell: isWindows,
            },
        );
        if (result.error) {
            throw new Error(`Could not run npm ci for the bundled node_modules: ${result.error.message}`);
        }
        if (result.status !== 0) {
            throw new Error(`npm ci failed for the bundled node_modules with exit code ${result.status}`);
        }
    }

    checkNodeModules({ manifest, agentsDirectory: workDirectory, problems, checked: [] });
    if (problems.length > 0) {
        throw new Error(`The fetched node_modules failed verification: ${problems.join('; ')}`);
    }

    const destination = path.join(agentsDirectory, descriptor.installPath);
    const temporaryDirectory = path.join(agentsDirectory, `${descriptor.installPath}.part`);
    if (fs.existsSync(temporaryDirectory)) {
        fs.rmSync(temporaryDirectory, { recursive: true, force: true });
    }
    fs.cpSync(installedDirectory, temporaryDirectory, { recursive: true });
    if (fs.existsSync(destination)) {
        fs.rmSync(destination, { recursive: true, force: true });
    }
    fs.renameSync(temporaryDirectory, destination);
    console.log(`Installed ${destination}`);
}

async function main() {
    const { command, options } = parseArguments(process.argv.slice(2));
    if (options.help || !command) {
        printUsage();
        return;
    }

    const manifest = readJson(defaultManifestPath, 'runtime manifest');
    const target = resolveTarget(options.target || hostTarget(), manifest);
    const agentsDirectory = path.resolve(options.agentsDirectory || defaultAgentsDirectory);

    if (command === 'verify') {
        const { problems, checked } = verifyInstalledTree({ manifest, agentsDirectory, target });
        for (const entry of checked) {
            console.log(`OK ${entry}`);
        }
        if (problems.length > 0) {
            for (const problem of problems) {
                console.error(`error: ${problem}`);
            }
            console.error(`Verification failed for ${target}: ${problems.length} problem(s).`);
            process.exitCode = 1;
            return;
        }
        console.log(`Verified ${checked.length} runtime entries for ${target}.`);
        return;
    }

    if (command === 'fetch') {
        const cacheDirectory = path.resolve(
            options.cacheDirectory || process.env.WU_RUNTIME_CACHE_DIR || path.join(os.tmpdir(), 'wu-agent-runtimes'),
        );
        await fetchBinary({
            label: `node-${target}`,
            descriptor: manifest.node.targets[target],
            agentsDirectory,
            cacheDirectory,
        });
        await fetchBinary({
            label: `dsh-acp-${target}`,
            descriptor: {
                ...manifest.dshAcp.targets[target],
                url: manifest.dshAcp.url,
                archiveSha256: manifest.dshAcp.archiveSha256,
                format: manifest.dshAcp.format,
            },
            agentsDirectory,
            cacheDirectory,
        });
        await fetchNodeModules({ manifest, agentsDirectory, cacheDirectory });
        const { problems } = verifyInstalledTree({ manifest, agentsDirectory, target });
        if (problems.length > 0) {
            for (const problem of problems) {
                console.error(`error: ${problem}`);
            }
            throw new Error('The installed runtimes failed verification after the fetch.');
        }
        console.log(`All runtimes for ${target} are installed and verified.`);
        return;
    }

    throw new Error(`Unknown command: ${command}`);
}

module.exports = {
    checkNodeModules,
    digestOfBuffer,
    digestOfFile,
    parseArguments,
    resolveTarget,
    verifyInstalledTree,
};

if (require.main === module) {
    main().catch((error) => {
        console.error(`error: ${error.message}`);
        process.exitCode = 1;
    });
}
