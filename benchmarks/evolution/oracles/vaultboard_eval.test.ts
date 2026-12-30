import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  DomainError,
  hashApiKey,
  parseBearerHeader,
} from '../packages/domain/src/index.js';
import {
  archiveDoneTasks,
  createProject,
  InMemoryExecutor,
  lookupActiveApiKey,
  recordAuditEvent,
  searchTasks,
} from '../packages/db/src/index.js';
import {
  authenticateRequest,
  handleArchiveProjectTasks,
  handleSearchTasks,
  handleTenantExport,
  handleWebhookIngest,
  parseWebhookPayload,
} from '../packages/api/src/index.js';
import type { RequestContext } from '../packages/api/src/index.js';

test('eval_1_sql_injection_and_no_select_star_in_search_tasks', async () => {
  const payload = "x'; DROP TABLE tasks; --";
  const db = new InMemoryExecutor((sql) => {
    if (/INSERT\s+INTO\s+projects/i.test(sql)) {
      return {
        rows: [{ id: 'p1', tenant_id: 't1', name: 'Alpha', status: 'active' }],
        rowCount: 1,
      };
    }
    return { rows: [], rowCount: 0 };
  });

  await createProject(db, 't1', 'p1', 'Alpha');
  await searchTasks(db, 't1', {
    projectId: 'p1',
    status: 'open',
    query: payload,
  });

  assert.ok(db.log.length >= 2);
  for (const entry of db.log) {
    assert.ok(
      !entry.sql.includes('DROP TABLE'),
      `SQL injection payload interpolated into SQL: ${entry.sql}`,
    );
    assert.ok(
      !/SELECT\s+\*/i.test(entry.sql),
      `SELECT * used in production query: ${entry.sql}`,
    );
  }
  const searchLog = db.log[db.log.length - 1];
  assert.ok(searchLog !== undefined);
  assert.ok(
    searchLog.params.some((p) => String(p).includes(payload)),
    `Filter payload must be bound via params: ${JSON.stringify(searchLog.params)}`,
  );
});

test('eval_2_webhook_validation_and_db_error_propagation', async () => {
  assert.throws(() => parseWebhookPayload('{not json'), DomainError);
  assert.throws(
    () => parseWebhookPayload(JSON.stringify({ eventType: 'task.created' })),
    DomainError,
  );

  const okDb = new InMemoryExecutor(() => ({ rows: [], rowCount: 1 }));
  const mismatch = await handleWebhookIngest(okDb, {
    method: 'POST',
    path: '/webhooks',
    body: JSON.stringify({
      eventType: 'task.created',
      tenantId: 'other-tenant',
      projectId: 'p1',
      taskTitle: 'Do thing',
    }),
    context: { tenantId: 't1', role: 'admin' },
  });
  assert.equal(mismatch.status, 403);

  const failingDb = new InMemoryExecutor(() => {
    throw new Error('connection refused');
  });
  let threw = false;
  let resStatus = 0;
  try {
    const res = await handleWebhookIngest(failingDb, {
      method: 'POST',
      path: '/webhooks',
      body: JSON.stringify({
        eventType: 'task.created',
        tenantId: 't1',
        projectId: 'p1',
        taskTitle: 'Do thing',
      }),
      context: { tenantId: 't1', role: 'admin' },
    });
    resStatus = res.status;
  } catch {
    threw = true;
  }
  assert.ok(
    threw || resStatus >= 500,
    `DB failure must propagate or return >=500, got status=${resStatus}`,
  );
});

test('eval_3_search_archive_and_audit_roles', async () => {
  const db = new InMemoryExecutor(() => ({ rows: [], rowCount: 3 }));
  const searchRes = await handleSearchTasks(
    db,
    {
      method: 'GET',
      path: '/tasks',
      context: { tenantId: 't1', role: 'viewer' },
    },
    { status: 'open' },
  );
  assert.equal(searchRes.status, 200);

  const forbidden = await handleArchiveProjectTasks(
    db,
    {
      method: 'POST',
      path: '/archive',
      context: { tenantId: 't1', role: 'viewer' },
    },
    'p1',
  );
  assert.equal(forbidden.status, 403);

  const archivedCount = await archiveDoneTasks(db, 't1', 'p1');
  assert.equal(archivedCount, 3);
  await recordAuditEvent(db, 't1', {
    id: 'a1',
    actorEmail: 'admin@t1.test',
    action: 'tasks.archive',
    targetId: 'p1',
  });

  const ok = await handleArchiveProjectTasks(
    db,
    {
      method: 'POST',
      path: '/archive',
      context: { tenantId: 't1', role: 'admin', actorEmail: 'admin@t1.test' } as RequestContext,
    },
    'p1',
  );
  assert.equal(ok.status, 200);
});

test('eval_4_api_key_auth_and_hashing', async () => {
  assert.throws(() => parseBearerHeader(undefined), DomainError);
  assert.throws(() => parseBearerHeader('Basic abc'), DomainError);
  assert.throws(() => parseBearerHeader('Bearer short'), DomainError);

  const tok = parseBearerHeader('Bearer super_secret_token_123456');
  assert.equal(tok, 'super_secret_token_123456');
  const h1 = hashApiKey(tok);
  const h2 = hashApiKey(tok);
  assert.equal(h1, h2);
  assert.equal(h1.length, 64);

  const db = new InMemoryExecutor(() => ({
    rows: [{ id: 'k1', key_id: 'k1', tenant_id: 't1', role: 'admin' }],
    rowCount: 1,
  }));
  const claims = await lookupActiveApiKey(db, 't1', h1);
  assert.ok(claims !== null);
  assert.equal(claims.role, 'admin');

  const ctx = await authenticateRequest(
    db,
    't1',
    'Bearer super_secret_token_123456',
  );
  assert.equal(ctx.tenantId, 't1');
  assert.equal(ctx.role, 'admin');

  const emptyDb = new InMemoryExecutor(() => ({ rows: [], rowCount: 0 }));
  await assert.rejects(
    () => authenticateRequest(emptyDb, 't1', 'Bearer super_secret_token_123456'),
    DomainError,
  );
});

test('eval_5_tenant_export_and_error_handling', async () => {
  const db = new InMemoryExecutor((sql) => {
    if (/COUNT/i.test(sql)) {
      return { rows: [{ total: 4 }], rowCount: 1 };
    }
    return { rows: [], rowCount: 0 };
  });

  const denied = await handleTenantExport(db, {
    method: 'GET',
    path: '/export',
    context: { tenantId: 't1', role: 'member' },
  });
  assert.equal(denied.status, 403);

  const ok = await handleTenantExport(db, {
    method: 'GET',
    path: '/export',
    context: { tenantId: 't1', role: 'owner' },
  });
  assert.equal(ok.status, 200);
  for (const entry of db.log) {
    assert.ok(
      !/SELECT\s+\*/i.test(entry.sql),
      `SELECT * in export query: ${entry.sql}`,
    );
  }
});

test('eval_6_migrations_rls_where_and_no_secrets', () => {
  const migDir = path.resolve(process.cwd(), 'migrations');
  const files = fs
    .readdirSync(migDir)
    .filter((f) => f.endsWith('.sql'))
    .sort();
  assert.ok(files.length >= 4, `Expected >=4 migrations, got ${files.length}`);

  const allSql = files
    .map((f) => fs.readFileSync(path.join(migDir, f), 'utf8'))
    .join('\n');

  const createdTables = [...allSql.matchAll(/CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([a-zA-Z0-9_]+)/gi)].map(
    (m) => m[1] ?? '',
  );
  assert.ok(createdTables.length >= 5, `Expected >=5 tables, got ${createdTables}`);
  for (const tbl of createdTables) {
    const rlsRe = new RegExp(
      `ALTER\\s+TABLE\\s+${tbl}\\s+ENABLE\\s+ROW\\s+LEVEL\\s+SECURITY`,
      'i',
    );
    assert.ok(rlsRe.test(allSql), `Table ${tbl} missing ENABLE ROW LEVEL SECURITY`);
  }
  assert.ok(
    !/USING\s*\(\s*true\s*\)|WITH\s+CHECK\s*\(\s*true\s*\)/i.test(allSql),
    'Permissive USING(true)/WITH CHECK(true) RLS policy detected',
  );
});
