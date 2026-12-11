import { useEffect } from 'react';
import { useStableCallback } from '../components/ui';
import { EXAMPLES, type ExampleTarget } from '../lib/examples';

const handlers = new Map<ExampleTarget, (data: unknown) => void>();

export function runExample(target: ExampleTarget, data: unknown = EXAMPLES[target]) {
  handlers.get(target)?.(data);
}

export function useExample<T>(target: ExampleTarget, fn: (data: T) => void) {
  const stable = useStableCallback(fn as (d: unknown) => void);
  useEffect(() => {
    handlers.set(target, stable);
    return () => {
      if (handlers.get(target) === stable) handlers.delete(target);
    };
  }, [target, stable]);
}
