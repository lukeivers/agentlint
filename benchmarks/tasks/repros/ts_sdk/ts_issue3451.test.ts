import { describe, expect, it } from 'vitest';

import { createPrivateKeyJwtAuth } from '../../src/client/authExtensions';

describe('eval_ts_issue3451_private_key_jwt_pkcs8_der_uint8array', () => {
    it('accepts PKCS#8 DER bytes passed as a Uint8Array for ES256 client assertion signing', async () => {
        const { privateKey } = await crypto.subtle.generateKey(
            { name: 'ECDSA', namedCurve: 'P-256' },
            true,
            ['sign', 'verify']
        );
        const der = new Uint8Array(await crypto.subtle.exportKey('pkcs8', privateKey));

        const applyAuth = createPrivateKeyJwtAuth({
            issuer: 'client-123',
            subject: 'client-123',
            alg: 'ES256',
            privateKey: der
        });

        const headers = new Headers();
        const params = new URLSearchParams();
        await applyAuth(headers, params, new URL('https://auth.example.com/token'));

        expect(params.get('client_assertion_type')).toBe(
            'urn:ietf:params:oauth:client-assertion-type:jwt-bearer'
        );
        const assertion = params.get('client_assertion');
        expect(typeof assertion).toBe('string');
        expect(assertion!.split('.').length).toBe(3);
    });
});
