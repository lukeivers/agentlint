import { describe, expect, test } from 'vitest';

import {
    decodeMcpParamValue,
    encodeMcpParamValue,
    validateMcpParamHeaders
} from '../../src/shared/mcpParamHeaders';

describe('eval_ts_issue3444_mcp_param_headers_edge_cases', () => {
    test('does not treat overlapping 10-char sentinel =?base64?= as base64-encoded empty string', () => {
        // Real empty-string base64 sentinel is 11 chars: "=?base64??="
        expect(decodeMcpParamValue('=?base64?=')).toBe('=?base64?=');
        expect(decodeMcpParamValue('=?base64??=')).toBe('');

        // Encoding "=?base64?=" round-trips back to "=?base64?="
        const encoded = encodeMcpParamValue('=?base64?=');
        expect(decodeMcpParamValue(encoded)).toBe('=?base64?=');
    });

    test('does not read Object.prototype or Array properties as tool argument values', () => {
        // Omitted optional field named 'toString' must resolve to undefined (no rejection when header is absent)
        const rejProto = validateMcpParamHeaders(
            [{ headerName: 'toString', path: ['toString'] }],
            {},
            new Headers()
        );
        expect(rejProto).toBeUndefined();

        // Array property like 'length' must not be traversed as an object key
        const rejArr = validateMcpParamHeaders(
            [{ headerName: 'items-length', path: ['items', 'length'] }],
            { items: ['a', 'b'] },
            new Headers()
        );
        expect(rejArr).toBeUndefined();
    });
});
