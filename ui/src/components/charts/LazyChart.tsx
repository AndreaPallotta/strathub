import { lazy, Suspense, type ComponentProps } from 'react';

const ChartRenderer = lazy(() => import('./chartRenderer'));

export default function LazyChart(props: ComponentProps<typeof ChartRenderer>) {
  return (
    <Suspense fallback={<div role="status" style={{ minHeight: props.height }}>Loading chart…</div>}>
      <ChartRenderer {...props} />
    </Suspense>
  );
}
