import type { ComponentChildren } from 'preact';
import { isConnectingError } from '../../data/api';
import { EmptyState, Skeleton } from '../../ds/Patterns';
import type { Resource } from './types';

export function ResourceView<T>({ value, empty, loading, layout = 'rows', children }: {
  value?: Resource<T>; empty: string; loading: string; layout?: import('../../ds/Skeleton').SkeletonLayout; children: (value: T) => ComponentChildren;
}) {
  // Reconnect is not a resource failure: keep prior data; skeleton only when nothing loaded yet.
  if (isConnectingError(value?.error)) {
    if (value?.data == null || value.data === '' || (Array.isArray(value.data) && !value.data.length)) {
      return <Skeleton layout={layout} label={loading}/>;
    }
  } else if (value?.error) {
    const text = value.error instanceof Error ? value.error.message : String(value.error);
    return <p role="alert">{text}</p>;
  }
  if (value?.loading && value.data == null) return <Skeleton layout={layout} label={loading}/>;
  if (value?.data == null || value.data === '' || (Array.isArray(value.data) && !value.data.length)) return <EmptyState title={empty}/>;
  return <>{children(value.data)}</>;
}
