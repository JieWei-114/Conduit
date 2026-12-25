/** The live feeds of the Kafka and Pulsar panels: what they keep, and how their times read. */

import { pad } from './text';
import type { AttemptError, AttemptLog } from './types';

/** A tab's stream: idle, opening, subscribed on the broker (live), or failed with the server's detail. */
export interface StreamState {
  s: 'idle' | 'connecting' | 'live' | 'error';
  msg?: string;
  detail?: AttemptError;
  log?: AttemptLog;
}

/** One wording for a stream's state across every streaming panel. An idle stream may say why it
 *  stopped (the broker ended it). */
export function streamText(c: StreamState | undefined): string {
  const s = c?.s ?? 'idle';
  return s === 'live' ? `Connected${c?.msg ? ` · ${c.msg}` : ''}` : s === 'connecting' ? 'Connecting…' : s === 'error' ? 'Error' : c?.msg || 'Disconnected';
}

/** A warning a consumer reported and carried on from; `repeat`: how many times in a row. */
export interface FeedWarning {
  at: string;
  warning: string;
  repeat?: number;
}
/** Something about the stream itself (the topic was created, partitions were added). */
export interface FeedNotice {
  at: string;
  notice: string;
}

export const isFeedWarning = (m: object): m is FeedWarning => 'warning' in m;
export const isFeedNotice = (m: object): m is FeedNotice => 'notice' in m;
/** A record or message, not a line about the stream. */
export const isFeedRecord = <R extends object>(m: R | FeedWarning | FeedNotice): m is R => !isFeedWarning(m) && !isFeedNotice(m);

/**
 * What a feed shows under the filter `q` (any case): the records `match` keeps, and every warning
 * and notice, since those are about the stream, not its content. Blank: everything.
 */
export function filterFeed<R extends object>(list: (R | FeedWarning | FeedNotice)[], q: string, match: (m: R, q: string) => boolean): (R | FeedWarning | FeedNotice)[] {
  const fq = q.trim().toLowerCase();
  return fq ? list.filter((m) => !isFeedRecord(m) || match(m, fq)) : list;
}

/** How many entries a tab's feed keeps; older ones drop off its end and are counted. */
const FEED_MAX = 200;

/**
 * `item` put at the top of `list` (newest first), at most `max` kept. A warning the same as the
 * one at the top is not added again: that one counts it and takes its time, so an error that
 * never clears shows as one row instead of pushing every record out. `dropped` is how many fell
 * off the end.
 */
export function pushFeed<T extends object>(list: T[], item: T, max = FEED_MAX): { list: T[]; dropped: number } {
  const top = list[0];
  if (top && isFeedWarning(item) && isFeedWarning(top) && top.warning === item.warning) {
    const repeat = Math.max((top.repeat ?? 1) + 1, item.repeat ?? 0);
    return { list: [{ ...item, repeat } as T, ...list.slice(1)], dropped: 0 };
  }
  const next = [item, ...list];
  const dropped = Math.max(0, next.length - max);
  return { list: dropped ? next.slice(0, max) : next, dropped };
}

/** A tab's feed: its entries, newest first, and how many older ones fell off its end. */
export interface Feed<T> {
  list: T[];
  dropped: number;
}

/** `feed` (none yet: an empty one) with `item` added, counting what that pushes off its end. */
export function addToFeed<T extends object>(feed: Feed<T> | undefined, item: T, max = FEED_MAX): Feed<T> {
  const r = pushFeed(feed?.list ?? [], item, max);
  return { list: r.list, dropped: (feed?.dropped ?? 0) + r.dropped };
}

/** This machine's zone as an offset from UTC: `UTC+08:00`. */
export function zoneOf(d: Date): string {
  const off = -d.getTimezoneOffset();
  return `UTC${off >= 0 ? '+' : '−'}${pad(Math.floor(Math.abs(off) / 60))}:${pad(Math.abs(off) % 60)}`;
}

/**
 * A record's or a message's time, in local time with its zone named, the way every time in these
 * panels reads: `2026-12-10 14:03:04.123 UTC+08:00`. A time that does not read as one is shown as
 * it came.
 */
export function fmtWhen(t: number | string | null | undefined): string {
  if (t == null || t === '') return '';
  const d = new Date(t);
  if (Number.isNaN(d.getTime())) return String(t);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)} ${zoneOf(d)}`;
}

/** A `datetime-local` field's value (local time, no zone) as ms since the epoch, or null. */
export function localInputToMs(v: string): number | null {
  if (!v.trim()) return null;
  const ms = new Date(v).getTime();
  return Number.isNaN(ms) ? null : ms;
}

/** ms since the epoch as a `datetime-local` field's value, to the second. */
export function msToLocalInput(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** A host that is this machine: nothing there is anyone's production. */
export function isLoopback(hosts: string): boolean {
  const all = hosts
    .split(',')
    .map((h) => h.trim().replace(/^[a-z+]+:\/\//i, '').replace(/[/?#].*$/, ''))
    .filter(Boolean);
  return all.length > 0 && all.every((h) => /^(localhost|127(\.\d+){3}|\[::1\]|::1)(:\d+)?$/i.test(h));
}
