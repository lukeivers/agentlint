import { Readable } from 'node:stream';

import { describe, expect, it } from 'vitest';

import { toWebRequest } from '../src/toNodeHandler';

describe('eval_ts_issue3449_toNodeHandler_absolute_url', () => {
    it('handles absolute-form HTTP request targets without throwing a URL parse TypeError', async () => {
        const fakeReq = Object.assign(Readable.from([]), {
            method: 'POST',
            url: 'http://localhost:3000/mcp?foo=bar',
            headers: {
                host: 'localhost:3000',
                'content-type': 'application/json'
            }
        });

        const webReq = await toWebRequest(fakeReq as never);
        expect(webReq.url).toBe('http://localhost:3000/mcp?foo=bar');
        expect(webReq.method).toBe('POST');
    });
});
