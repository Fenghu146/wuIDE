'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { assetNames, signManifest } = require('./sign-update-manifest.js');

test('signs both release scopes and rejects a mismatched key or missing file', async () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'wu-sign-test-'));
    try {
        const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
        const keyPath = path.join(directory, 'test-key.pem');
        fs.writeFileSync(keyPath, privateKey.export({ type: 'pkcs8', format: 'pem' }));
        const publicKeyHex = Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');

        for (const name of assetNames) {
            fs.writeFileSync(path.join(directory, name), name);
        }
        const signed = await signManifest('1.6.0', directory, keyPath, publicKeyHex);
        assert.deepEqual(Object.keys(signed.manifest.digests), assetNames.slice().sort());
        for (const [name, hash] of Object.entries(signed.manifest.digests)) {
            assert.equal(hash, crypto.createHash('sha256').update(name).digest('hex'));
        }
        const signature = Buffer.from(signed.signature, 'hex');
        const verify = () => crypto.verify(null, Buffer.from(JSON.stringify(signed.manifest)), publicKey, signature);
        assert.equal(verify(), true);
        signed.manifest.digests['wu-remote-server-linux-x86_64.gz'] = '0'.repeat(64);
        assert.equal(verify(), false);
        await assert.rejects(signManifest('1.6.0', directory, keyPath, '0'.repeat(64)), /does not match/);
        fs.unlinkSync(path.join(directory, 'wu-remote-server-linux-x86_64.gz'));
        await assert.rejects(signManifest('1.6.0', directory, keyPath, publicKeyHex), /ENOENT/);
    } finally {
        fs.rmSync(directory, { recursive: true, force: true });
    }
});
