'use strict';

// Run on the maintainer's offline signing machine, never in CI.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { pipeline } = require('node:stream/promises');

const assetNames = [
    'IDE-aarch64.dmg',
    'IDE-x86_64.dmg',
    'IDE-x86_64.exe',
    'ide-linux-aarch64.tar.gz',
    'ide-linux-x86_64.tar.gz',
    'wu-remote-server-linux-aarch64.gz',
    'wu-remote-server-linux-x86_64.gz',
    'wu-remote-server-macos-aarch64.gz',
    'wu-remote-server-macos-x86_64.gz',
    'wu-remote-server-windows-x86_64.gz',
];

async function signManifest(version, assetDirectory, privateKeyPath, expectedPublicKey) {
    if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version)) {
        throw new Error('Expected a release version without a v prefix or build metadata.');
    }
    const privateKey = crypto.createPrivateKey(fs.readFileSync(privateKeyPath));
    if (privateKey.asymmetricKeyType !== 'ed25519') {
        throw new Error('An Ed25519 private key is required.');
    }
    const publicKey = crypto.createPublicKey(privateKey).export({ format: 'jwk' });
    const publicKeyHex = Buffer.from(publicKey.x, 'base64url').toString('hex');
    if (!/^[a-fA-F0-9]{64}$/.test(expectedPublicKey) ||
        publicKeyHex !== expectedPublicKey.toLowerCase()) {
        throw new Error('Signing key does not match the public key embedded in the release.');
    }

    const digests = {};
    // Rust serializes the BTreeMap in lexicographical order.
    for (const name of assetNames.slice().sort()) {
        const assetPath = path.join(assetDirectory, name);
        const stat = fs.lstatSync(assetPath);
        if (!stat.isFile() || stat.size === 0) {
            throw new Error(`Expected a non-empty regular release asset: ${name}`);
        }
        const hash = crypto.createHash('sha256');
        await pipeline(fs.createReadStream(assetPath), hash);
        digests[name] = hash.digest('hex');
    }
    const manifest = { format_version: 1, version, digests };
    return {
        manifest,
        signature: crypto.sign(null, Buffer.from(JSON.stringify(manifest)), privateKey).toString('hex'),
    };
}

async function main(args) {
    if (args.length !== 5) {
        throw new Error(
            'Usage: node script/sign-update-manifest.js <version> <asset-directory> <offline-private-key.pem> <public-key-hex> <output.json>'
        );
    }
    const [version, directory, key, publicKey, output] = args;
    const signed = await signManifest(version, directory, key, publicKey);
    fs.writeFileSync(output, JSON.stringify(signed) + '\n', { flag: 'wx' });
}

if (require.main === module) {
    main(process.argv.slice(2)).catch((error) => {
        console.error(error.message);
        process.exitCode = 1;
    });
}

module.exports = { assetNames, signManifest };
