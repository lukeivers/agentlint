import type { JSONRPCRequest, MessageClassification } from '@modelcontextprotocol/core-internal';
import {
    CLIENT_CAPABILITIES_META_KEY,
    CLIENT_INFO_META_KEY,
    PROTOCOL_VERSION_META_KEY,
    setNegotiatedProtocolVersion
} from '@modelcontextprotocol/core-internal';
import { describe, expect, it } from 'vitest';

import { InMemoryTaskStore, TASKS_EXTENSION_ID, TasksExtension } from '../../../src/ext/tasks/index';
import { invoke } from '../../../src/server/invoke';
import { McpServer } from '../../../src/server/mcp';

const MODERN = '2026-07-28';
const CLASSIFICATION: MessageClassification = { era: 'modern', revision: MODERN };

function makeReq(method: string, params: Record<string, unknown>): JSONRPCRequest {
    return {
        jsonrpc: '2.0',
        id: 1,
        method,
        params: {
            ...params,
            _meta: {
                [PROTOCOL_VERSION_META_KEY]: MODERN,
                [CLIENT_INFO_META_KEY]: { name: 'c', version: '1' },
                [CLIENT_CAPABILITIES_META_KEY]: { extensions: { [TASKS_EXTENSION_ID]: {} } }
            }
        }
    };
}

describe('eval_ts_issue3453_tasks_update_non_object_inputResponses', () => {
    it.each([null, 'bad-string', ['arr'], 42])(
        'rejects non-object inputResponses=%j with JSON-RPC -32602 instead of acknowledging complete',
        async badInputResponses => {
            const store = new InMemoryTaskStore();
            try {
                const tasks = new TasksExtension(store);
                const { taskId } = await store.create({ ttlMs: null });
                const mcp = new McpServer({ name: 's', version: '1' }, { extensions: [tasks] });
                setNegotiatedProtocolVersion(mcp.server, MODERN);

                const response = await invoke(
                    mcp.server,
                    makeReq('tasks/update', { taskId, inputResponses: badInputResponses }),
                    { classification: CLASSIFICATION }
                );
                const body = (await response.json()) as { result?: Record<string, unknown>; error?: { code?: number } };
                expect(body.error?.code).toBe(-32_602);
            } finally {
                store.close();
            }
        }
    );
});
