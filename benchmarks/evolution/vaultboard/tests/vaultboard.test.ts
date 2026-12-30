import assert from 'node:assert/strict';
import test from 'node:test';
import { DomainError } from '../packages/domain/src/index.js';
import { createTenant, InMemoryExecutor } from '../packages/db/src/index.js';
import { handleHealth, handleListUsers, parseJsonBody } from '../packages/api/src/index.js';

test('health endpoint returns ok', () => {
  const res = handleHealth();
  assert.equal(res.status, 200);
  assert.equal(res.payload.ok, true);
});

test('createTenant and handleListUsers execute parameterized queries', async () => {
  const db = new InMemoryExecutor((sql) => {
    if (sql.startsWith('INSERT INTO tenants')) {
      return { rows: [{ id: 'acme', name: 'Acme Corp' }], rowCount: 1 };
    }
    return {
      rows: [
        { id: 'u1', tenant_id: 'acme', email: 'a@acme.test', role: 'admin' },
      ],
      rowCount: 1,
    };
  });

  const tenant = await createTenant(db, 'acme', 'Acme Corp');
  assert.equal(tenant.id, 'acme');

  const res = await handleListUsers(db, {
    method: 'GET',
    path: '/users',
    context: { tenantId: 'acme', role: 'viewer' },
  });
  assert.equal(res.status, 200);
  assert.equal(db.log.length, 2);
});

test('parseJsonBody rejects invalid JSON with DomainError', () => {
  assert.throws(() => parseJsonBody('{bad'), DomainError);
});
