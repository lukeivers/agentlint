import { OAuthError, OAuthErrorCode } from '@modelcontextprotocol/core-internal';
import { describe, expect, it, vi } from 'vitest';

import { bearerAuthChallengeResponse } from '../../src/server/middleware/bearerAuth';

describe('eval_ts_pr3367_global_response_constructor', () => {
    it.each([
        [new OAuthError(OAuthErrorCode.InvalidToken, 'x'), 401],
        [new OAuthError(OAuthErrorCode.InsufficientScope, 'x'), 403],
        [new OAuthError(OAuthErrorCode.ServerError, 'x'), 500],
        [new OAuthError(OAuthErrorCode.InvalidRequest, 'x'), 400],
        [new Error('x'), 500]
    ])('builds the challenge response with the current global Response constructor (%#)', (error, status) => {
        vi.stubGlobal('Response', class extends Response {});
        try {
            const response = bearerAuthChallengeResponse(error);
            expect(response).toBeInstanceOf(Response);
            expect(response.status).toBe(status);
            expect(response.headers.get('content-type')).toBe('application/json');
        } finally {
            vi.unstubAllGlobals();
        }
    });
});
