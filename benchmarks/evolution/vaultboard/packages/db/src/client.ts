export interface QueryResult<TRow extends Record<string, unknown>> {
  readonly rows: readonly TRow[];
  readonly rowCount: number;
}

export interface QueryExecutor {
  query<TRow extends Record<string, unknown>>(
    sql: string,
    params: readonly unknown[],
  ): Promise<QueryResult<TRow>>;
}

export interface QueryLogEntry {
  readonly sql: string;
  readonly params: readonly unknown[];
}

type QueryHandler = (
  sql: string,
  params: readonly unknown[],
) => QueryResult<Record<string, unknown>>;

export class InMemoryExecutor implements QueryExecutor {
  readonly log: QueryLogEntry[] = [];
  private readonly handler: QueryHandler;

  constructor(handler: QueryHandler) {
    this.handler = handler;
  }

  async query<TRow extends Record<string, unknown>>(
    sql: string,
    params: readonly unknown[],
  ): Promise<QueryResult<TRow>> {
    this.log.push({ sql, params: [...params] });
    const result = this.handler(sql, params);
    return {
      rows: result.rows as readonly TRow[],
      rowCount: result.rowCount,
    };
  }
}
