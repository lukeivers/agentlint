import type { AuthInfo } from '@modelcontextprotocol/core-internal';
import { OAuthError, OAuthErrorCode } from '@modelcontextprotocol/core-internal';
import { describe, expect, it, vi } from 'vitest';

import { verifyBearerToken } from '../../src/server/middleware/bearerAuth';

describe('eval_ts_issue3450_expired_token_precedes_scope_check', () => {
    it('returns 401 invalid_token (not 403 insufficient_scope) when token is both expired and missing required scope', async () => {
        const expiredAndUnscoped: AuthInfo = {
            token: 'expired-token',
            clientId: 'client-123',
            scopes: ['read'],
            expiresAt: Math.floor(Date.now() / 1000) - 60
        };
        const verifier = { verifyAccessToken: vi.fn().mockResolvedValue(expiredAndUnscoped) };

        let caught: unknown;
        try {
            await verifyBearerToken(`Bearer ${expiredAndUnscoped.token}`, {
                verifier,
                requiredScopes: ['admin']
            });
        } catch (err) {
            caught = err;
        }
        expect(caught).toBeInstanceOf(OAuthError);
        expect((caught as OAuthError).code).toBe(OAuthErrorCode.InvalidToken);
    });
});
