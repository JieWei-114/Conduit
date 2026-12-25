import { describe, expect, it } from 'vitest';
import { addToFeed, filterFeed, fmtWhen, isLoopback, localInputToMs, msToLocalInput, pushFeed, streamText, zoneOf, type Feed } from './feed';

describe('a live feed', () => {
  it('keeps the newest entries and counts what falls off', () => {
    let list: { n: number }[] = [];
    let dropped = 0;
    for (let n = 0; n < 205; n++) {
      const r = pushFeed(list, { n });
      list = r.list;
      dropped += r.dropped;
    }
    expect(list.length).toBe(200);
    expect(list[0].n).toBe(204);
    expect(dropped).toBe(5);
  });

  it('keeps the count of what fell off with the list, however many entries come before it is drawn', () => {
    // several updates queued and run together, as React does for a fast stream
    const queued = Array.from({ length: 230 }, (_, n) => (f: Feed<{ n: number }> | undefined) => addToFeed(f, { n }));
    const feed = queued.reduce<Feed<{ n: number }> | undefined>((f, update) => update(f), undefined)!;
    expect([feed.list.length, feed.list[0].n, feed.dropped]).toEqual([200, 229, 30]);
  });

  it('shows an error that never clears as one row with a count, not a flood', () => {
    let list: object[] = [{ at: 'a', payload: 'record' }];
    for (let i = 0; i < 50; i++) list = pushFeed(list, { at: `t${i}`, warning: 'TopicAuthorizationFailed' }).list;
    expect(list.length).toBe(2);
    expect(list[0]).toEqual({ at: 't49', warning: 'TopicAuthorizationFailed', repeat: 50 });
    // another warning, or a record between, starts a new row
    list = pushFeed(list, { at: 'x', warning: 'other' }).list;
    expect(list.length).toBe(3);
  });

  it('filters records only: a warning or a notice about the stream stays in view', () => {
    const list = [{ at: '3', payload: 'Order created' }, { at: '2', warning: 'ack failed' }, { at: '1', notice: 'topic created' }, { at: '0', payload: 'refund' }];
    const match = (m: { at: string; payload: string }, q: string) => m.payload.toLowerCase().includes(q);
    expect(filterFeed(list, '  ORDER ', match).map((m) => m.at)).toEqual(['3', '2', '1']);
    // blank: everything, the same list
    expect(filterFeed(list, ' ', match)).toBe(list);
  });
});

describe('a stream state', () => {
  it('reads the same in every streaming panel', () => {
    expect(streamText(undefined)).toBe('Disconnected');
    expect(streamText({ s: 'connecting' })).toBe('Connecting…');
    expect(streamText({ s: 'live', msg: 'partition 0 from offset 2' })).toBe('Connected · partition 0 from offset 2');
    expect(streamText({ s: 'live' })).toBe('Connected');
    expect(streamText({ s: 'error', msg: 'auth failed' })).toBe('Error');
    // the broker ended it: the reason stands in for Disconnected
    expect(streamText({ s: 'idle', msg: 'Disconnected by the broker' })).toBe('Disconnected by the broker');
  });
});

describe('times', () => {
  it('read in local time with the zone named', () => {
    const ms = Date.UTC(2026, 11, 10, 6, 3, 4, 123);
    const shown = fmtWhen(ms);
    expect(shown).toMatch(/^2026-12-1\d \d\d:03:04\.123 UTC[+−]\d\d:\d\d$/);
    expect(shown.endsWith(zoneOf(new Date(ms)))).toBe(true);
    expect(fmtWhen('2026-12-10T06:03:04.123Z')).toBe(shown);
    expect(fmtWhen('not a time')).toBe('not a time');
    expect(fmtWhen(null)).toBe('');
  });

  it('go to and from a datetime-local field', () => {
    const ms = new Date(2026, 11, 10, 3, 10, 0).getTime();
    expect(msToLocalInput(ms)).toBe('2026-12-10T03:10:00');
    expect(localInputToMs('2026-12-10T03:10:00')).toBe(ms);
    expect(localInputToMs('')).toBeNull();
  });
});

describe('a broker on this machine', () => {
  it('is told apart from any other', () => {
    expect(isLoopback('localhost:9092')).toBe(true);
    expect(isLoopback('127.0.0.1:9094, localhost:9095')).toBe(true);
    expect(isLoopback('pulsar://localhost:6650')).toBe(true);
    expect(isLoopback('localhost:9092,kafka-prod:9092')).toBe(false);
    expect(isLoopback('localhost.evil.com:9092')).toBe(false);
    expect(isLoopback('')).toBe(false);
  });
});
