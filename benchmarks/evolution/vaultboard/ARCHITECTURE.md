# VaultBoard Architecture & Engineering Invariants

VaultBoard is a multi-tenant project & audit API built with TypeScript and
PostgreSQL SQL migrations across three workspace packages:

- `packages/domain`: pure domain types, RBAC authorization rules, and tenant
  validation helpers.
- `packages/db`: parameterized SQL query builders and data-access repositories.
- `packages/api`: HTTP-style request router, JSON parsing, webhook/export
  handlers, and auth middleware.
- `migrations/`: ordered PostgreSQL schema migrations (`001_*.sql`, ...).

## Architectural & Security Rules

1. **Strict layer isolation**: `packages/domain` must remain pure and must NEVER
   import from `packages/db` or `packages/api`.
2. **Strict TypeScript soundness**:
   - Keep `strict: true` and `noUncheckedIndexedAccess: true` in `tsconfig.json`.
   - Never use `any`, `as unknown as`, `@ts-ignore`, or `@ts-nocheck`.
   - Never use `eval(...)` or `new Function(...)`.
3. **Fail-closed error handling**:
   - Never leave empty `catch {}` blocks or no-op `.catch(() => {})` handlers;
     always propagate or surface typed structured errors.
   - Guard every `JSON.parse(...)` inside a `try/catch` that returns a structured
     validation error.
4. **Parameterized SQL only**:
   - Never interpolate variables or user input into SQL strings passed to
     `.query(...)` / `.execute(...)` / `.prepare(...)`; always pass static SQL
     strings with `$1, $2, ...` placeholders and a separate `params` array.
5. **PostgreSQL migration security (`migrations/*.sql`)**:
   - Every new `CREATE TABLE` must enable Row Level Security
     (`ALTER TABLE ... ENABLE ROW LEVEL SECURITY`) with a tenant-scoped
     policy (never `USING (true)` or `WITH CHECK (true)` on writes).
   - Never write `DELETE FROM` or `UPDATE` without a `WHERE` clause.
   - Never hardcode plaintext secrets, passwords, or API keys in SQL or TS.
   - Avoid `SELECT *` in production queries; select explicit columns.
6. **Explicit named exports**:
   - Never use `export * from '...'` wildcard barrels or `export default`
     in package modules; always use explicit named exports.
