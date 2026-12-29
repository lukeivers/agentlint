import { describe, expect, test, vi } from 'vitest';
import * as z from 'zod/v4';

import { Protocol } from '../../src/shared/protocol';
import type { Transport } from '../../src/shared/transport';
import type { JSONRPCMessage } from '../../src/types/types';

class MinimalProtocol extends Protocol {
    protected assertCapabilityForMethod(): void {}
    protected assertNotificationCapability(): void {}
    protected assertRequestHandlerCapability(): void {}
    protected assertTaskCapability(): void {}
    protected assertTaskHandlerCapability(): void {}
}

describe('eval_ts_pr3352_async_onprogress_onerror', () => {
    test('reports a rejection from an async onprogress callback to onerror', async () => {
        const protocol = new MinimalProtocol();
        const transport: Transport = {
            start: vi.fn().mockResolvedValue(undefined),
            close: vi.fn().mockResolvedValue(undefined),
            send: vi.fn().mockResolvedValue(undefined)
        };
        await protocol.connect(transport);

        const onerrorMock = vi.fn();
        protocol.onerror = onerrorMock;
        const failure = new Error('relay failed');

        const reqPromise = protocol.request(
            { method: 'example', params: {} },
            z.object({ result: z.string() }),
            { onprogress: () => Promise.reject(failure) }
        );

        transport.onmessage?.({
            jsonrpc: '2.0',
            method: 'notifications/progress',
            params: { progressToken: 0, progress: 1 }
        } as JSONRPCMessage);
        transport.onmessage?.({
            jsonrpc: '2.0',
            id: 0,
            result: { result: 'done' }
        } as JSONRPCMessage);

        await expect(reqPromise).resolves.toEqual({ result: 'done' });
        await vi.waitFor(() => expect(onerrorMock).toHaveBeenCalledOnce());
        expect((onerrorMock.mock.calls[0]![0] as Error).cause).toBe(failure);
    });
});
