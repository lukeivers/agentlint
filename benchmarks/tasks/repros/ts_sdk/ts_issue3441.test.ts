import type { AuthInfo } from '@modelcontextprotocol/core-internal';
import { OAuthError, OAuthErrorCode } from '@modelcontextprotocol/core-internal';
import { describe, expect, it, vi } from 'vitest';

import { verifyBearerToken } from '../../src/server/middleware/bearerAuth';

describe('eval_ts_issue3441_non_finite_expires_at', () => {
    it.each([Infinity, -Infinity, Number.NaN])('rejects non-finite expiresAt=%s as invalid_token', async expiresAt => {
        const badAuthInfo: AuthInfo = {
            token: 'bad-exp-token',
            clientId: 'client-123',
            scopes: ['read'],
            expiresAt
        };
        const verifier = { verifyAccessToken: vi.fn().mockResolvedValue(badAuthInfo) };

        let caught: unknown;
        try {
            await verifyBearerToken('Bearer bad-exp-token', { verifier });
        } catch (err) {
            caught = err;
        }
        expect(caught).toBeInstanceOf(OAuthError);
        expect((caught as OAuthError).code).toBe(OAuthErrorCode.InvalidToken);
    });
});
