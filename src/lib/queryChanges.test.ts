import { describe, expect, it } from 'vitest';
import { mongoChange, redisChange, redisSwitchesDb, sqlChange, targetOf } from './queryChanges';

describe('sqlChange', () => {
  it('lets plain reads run at once', () => {
    for (const q of [
      'SELECT * FROM t',
      '  select 1',
      'show tables',
      'SHOW CREATE TABLE t',
      'EXPLAIN SELECT 1',
      'with x as (select 1) select * from x',
      '-- note\nSELECT 1;',
      "SELECT 'delete from t; drop table x' AS s",
      'SELECT $$ drop table t $$',
      '/* insert */ SELECT 1',
      "SELECT * FROM settings WHERE name = 'into'",
      // a write word as a function or a column is still a read
      "SELECT replace(name, 'a', 'b') FROM t",
      'SELECT copy, do, set FROM t',
      'SELECT * FROM t WHERE "update" = 1',
      'EXPLAIN DELETE FROM t',
    ])
      expect(sqlChange(q, 'postgres'), q).toBeNull();
  });

  it('still finds a write where a statement goes', () => {
    expect(sqlChange('WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x', 'postgres')?.what).toBe('WITH … (writes)');
    expect(sqlChange('WITH u AS (UPDATE t SET a = 1 RETURNING *) SELECT * FROM u', 'postgres')?.what).toBe('WITH … (writes)');
    expect(sqlChange('SELECT * FROM t LOCK IN SHARE MODE', 'mysql')?.what).toBe('SELECT … (locks or changes state)');
  });
  it('names what changes data', () => {
    expect(sqlChange('DELETE FROM t', 'postgres')?.what).toBe('DELETE');
    expect(sqlChange('drop table t', 'postgres')?.what).toBe('DROP');
    expect(sqlChange('/* x */ update t set a=1', 'postgres')?.what).toBe('UPDATE');
    expect(sqlChange('SELECT 1; DROP TABLE t', 'postgres')?.what).toBe('2 statements');
    expect(sqlChange('with d as (delete from t returning *) select * from d', 'postgres')?.what).toBe('WITH … (writes)');
  });
  it('is not fooled by comment markers inside strings or MySQL operators', () => {
    expect(sqlChange("SELECT '--'; DELETE FROM t", 'postgres')?.what).toBe('2 statements');
    expect(sqlChange("SELECT '/*'; DELETE FROM t; SELECT '*/'", 'postgres')?.what).toBe('3 statements');
    expect(sqlChange('SELECT 1--1; DELETE FROM t', 'mysql')?.what).toBe('2 statements');
    expect(sqlChange('SELECT 1 # ; DELETE FROM t', 'postgres')?.what).toBe('2 statements');
    expect(sqlChange('SELECT 1 /*! INTO OUTFILE "/tmp/x" */', 'mysql')?.what).toBe('an executable comment');
  });
  it('catches reads that write, lock or run', () => {
    expect(sqlChange('SELECT * INTO backup FROM t', 'postgres')?.what).toBe('SELECT … (writes)');
    expect(sqlChange("SELECT * FROM t INTO OUTFILE '/tmp/x'", 'mysql')?.what).toBe('SELECT … (writes)');
    expect(sqlChange('SELECT * FROM t FOR UPDATE', 'postgres')?.what).toBe('SELECT … (locks or changes state)');
    expect(sqlChange("SELECT nextval('s')", 'postgres')?.what).toBe('SELECT … (locks or changes state)');
    expect(sqlChange('SELECT pg_terminate_backend(42)', 'postgres')?.what).toBe('SELECT … (locks or changes state)');
    expect(sqlChange('EXPLAIN ANALYZE DELETE FROM t', 'postgres')?.what).toBe('EXPLAIN ANALYZE (runs it)');
    expect(sqlChange('EXPLAIN ANALYSE DELETE FROM t', 'postgres')?.what).toBe('EXPLAIN ANALYZE (runs it)');
    expect(sqlChange('EXPLAIN ANALYZE SELECT 1', 'postgres')?.what).toBe('EXPLAIN ANALYZE (runs it)');
  });
  // a typo or a stalling call was called a change of data; it is only not known to be a read
  it('says when it cannot tell, apart from what it knows writes', () => {
    expect(sqlChange('SELEC * FROM t', 'postgres')).toEqual({ what: '"SELEC"', sure: false });
    expect(sqlChange('SELECT pg_sleep(5)', 'postgres')).toEqual({ what: 'SELECT … pg_sleep()', sure: false });
    expect(sqlChange('SELECT 1 /*! INTO OUTFILE "/tmp/x" */', 'mysql')?.sure).toBe(false);
    expect(sqlChange('DELETE FROM t', 'postgres')?.sure).toBe(true);
    expect(sqlChange('BEGIN', 'postgres')?.sure).toBe(true);
    expect(sqlChange('SELECT 1; DELETE FROM t', 'postgres')).toEqual({ what: '2 statements', sure: true });
    expect(sqlChange('SELECT 1; SELEC 2', 'postgres')).toEqual({ what: '2 statements', sure: false });
    // a script of reads only reads
    expect(sqlChange('SELECT 1; SELECT 2', 'postgres')).toBeNull();
    expect(mongoChange('{"command":{"dropDatabase":1}}')?.sure).toBe(true);
    expect(mongoChange('{"command":{"fooBar":1}}')).toEqual({ what: 'command fooBar', sure: false });
  });
  // each hid its DELETE from the check: what one database reads as a comment or an escape, another does not
  it('splits a text as its own database does', () => {
    const wipes: [string, 'postgres' | 'mysql' | 'clickhouse'][] = [
      ["SELECT 1 # don't\n; DELETE FROM users;", 'mysql'],
      ["SELECT * FROM a WHERE p LIKE '%\\'; DELETE FROM users;", 'postgres'],
      ["SELECT 1 --don't\n; DELETE FROM users;", 'postgres'],
      ["SELECT 1 --don't\r; DELETE FROM users;", 'postgres'],
      ["SELECT 1 /* a /* b */ ' */; DELETE FROM users; --'", 'postgres'],
      ["SELECT E'\\''; DELETE FROM users; --'", 'postgres'],
      ["SELECT $a1$'$a1$; DELETE FROM users; --'", 'postgres'],
      ['SELECT "a\\"", 1; DELETE FROM users; -- "', 'mysql'],
      ['SELECT `a\\`; DELETE FROM users; -- `', 'mysql'],
      ["SELECT 1 # don't\n; DELETE FROM users", 'clickhouse'],
    ];
    for (const [q, d] of wipes) expect(sqlChange(q, d)?.sure, `${d}: ${q}`).toBe(true);
    // and none of it makes a plain read ask
    const reads: typeof wipes = [
      ["SELECT 1 # don't; DELETE FROM users", 'mysql'],
      ["SELECT 'it\\'s; DELETE FROM users'", 'mysql'],
      ["SELECT * FROM a WHERE p LIKE '%\\'", 'postgres'],
      ["SELECT 1 --don't; DELETE FROM users", 'postgres'],
      ["SELECT $a1$; DELETE FROM users$a1$, a -> '$.b' FROM t WHERE id = $1", 'postgres'],
      ['SELECT 1 /*! plain in Postgres */', 'postgres'],
    ];
    for (const [q, d] of reads) {
      const c = sqlChange(q, d);
      // the one a server without backslash escapes would run as two is asked about, not called a change
      if (q.includes("it\\'s")) expect(c).toEqual({ what: 'a backslash in a string', sure: false });
      else expect(c, `${d}: ${q}`).toBeNull();
    }
  });
  it('asks when the database could split the text another way', () => {
    // standard_conforming_strings off: the string ends at the second quote, and the DELETE runs
    expect(sqlChange("SELECT 'a\\''; DELETE FROM users; --'", 'postgres')).toEqual({ what: 'a backslash in a string', sure: false });
    expect(sqlChange("SELECT 'left open; DELETE FROM users", 'mysql')).toEqual({ what: 'a quote left open', sure: false });
    expect(sqlChange('SELECT 1 /* left open', 'postgres')).toEqual({ what: 'a comment left open', sure: false });
    expect(sqlChange('SELECT 1 /*M! INTO OUTFILE "/tmp/x" */', 'mysql')?.sure).toBe(false);
  });
});

describe('mongoChange', () => {
  it('lets finds and plain aggregates run at once', () => {
    expect(mongoChange('{"collection":"u","filter":{}}')).toBeNull();
    expect(mongoChange('{"collection":"u","pipeline":[{"$match":{}}]}')).toBeNull();
    expect(mongoChange('{"command":{"listCollections":1}}')).toBeNull();
  });
  it('names commands and pipelines that write', () => {
    expect(mongoChange('{"command":{"dropDatabase":1}}')?.what).toBe('command dropDatabase');
    expect(mongoChange('{"collection":"u","pipeline":[{"$out":"x"}]}')?.what).toBe('aggregate with $out/$merge');
    expect(mongoChange('{"command":{"aggregate":"u","pipeline":[{"$merge":{"into":"x"}}],"cursor":{}}}')?.what).toBe('command aggregate with $out/$merge');
  });

  it('reads an aggregate command and listDatabases at once, as the server does', () => {
    expect(mongoChange('{"command":{"aggregate":"u","pipeline":[{"$match":{}}],"cursor":{}}}')).toBeNull();
    expect(mongoChange('{"command":{"listDatabases":1}}')).toBeNull();
  });
});

describe('redisChange', () => {
  it('lets ordinary reads and writes run at once', () => {
    expect(redisChange([['GET', 'a'], ['SET', 'a', '1'], ['HSET', 'h', 'f', 'v'], ['EXPIRE', 'a', '60'], ['SORT', 'l']])).toBeNull();
  });
  it('names what empties, deletes, runs code, blocks or reconfigures', () => {
    expect(redisChange([['get', 'a'], ['flushall']])).toBe('FLUSHALL');
    expect(redisChange([['DEL', 'a'], ['del', 'b'], ['CONFIG', 'SET', 'x', 'y']])).toBe('DEL, CONFIG');
    expect(redisChange([['EVAL', "return redis.call('FLUSHALL')", '0']])).toBe('EVAL');
    expect(redisChange([['EXPIRE', 'a', '0']])).toBe('EXPIRE ≤ 0');
    expect(redisChange([['SORT', 'l', 'STORE', 'dst']])).toBe('SORT … STORE');
    expect(redisChange([['BLPOP', 'q', '0']])).toBe('BLPOP');
    expect(redisChange([['LPOP', 'q'], ['ZPOPMIN', 'z']])).toBe('LPOP, ZPOPMIN');
    expect(redisChange([['XGROUP', 'DESTROY', 's', 'g']])).toBe('XGROUP DESTROY');
    expect(redisChange([['XGROUP', 'CREATE', 's', 'g', '$']])).toBeNull();
  });
  it('notices a batch that switches database', () => {
    expect(redisSwitchesDb([['SELECT', '2'], ['FLUSHDB']])).toBe(true);
    expect(redisSwitchesDb([['GET', 'a']])).toBe(false);
  });
});

describe('targetOf', () => {
  it('shows host, port and database without the password', () => {
    expect(targetOf('postgres://u:secret@db.example:5432/app?sslmode=require')).toBe('db.example:5432/app');
    expect(targetOf('redis://:pw@127.0.0.1:6379/2')).toBe('127.0.0.1:6379/2');
  });

  it('never shows the password of a libpq key=value string', () => {
    const t = targetOf("host=db.internal port=5433 dbname=app user=me password='s3 cret'");
    expect(t).toBe('db.internal:5433/app');
    expect(targetOf('dbname=app password=s3cret')).toBe('localhost/app');
  });
});
