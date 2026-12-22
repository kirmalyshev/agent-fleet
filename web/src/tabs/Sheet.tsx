// Dense data is rows: one table in a panel, scrolling inside itself when it has to.
import type {ReactNode} from 'react';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Text} from '@astryxdesign/core/Text';

export type Cells = Record<string, unknown>;
export type Column<T> = {key: string; header: string; width: number; cell: (row: T) => ReactNode; end?: boolean; isWideOnly?: boolean; isFirstOnPhone?: boolean};

export const Words = ({children}: {children: ReactNode}) => <Text type="code" wordBreak="break-all">{children}</Text>;
export const Plain = ({children}: {children: ReactNode}) => <Text type="supporting" hasTabularNumbers>{children}</Text>;
export const Dim = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" wordBreak="break-word">{children}</Text>;

/** `empty` is the old tab's own two lines; a filter that matches nothing has its own. */
export function Sheet<T extends {key: string}>({rows, columns, filter, empty}: {rows: T[]; columns: Column<T>[]; filter: string; empty?: [string, string]}) {
  const isNarrow = useMediaQuery('(max-width: 640px)');
  if (!rows.length) {
    const [title, description] = filter.trim() ? ['Nothing matches the filter', 'Clear the filter to see everything.'] : (empty ?? ['Nothing here', '']);
    return <EmptyState headingLevel={2} isCompact title={title} description={description} />;
  }
  // A phone leaves out the wide-only columns and shows the marked ones beside the first.
  const [first, ...rest] = columns.filter(c => !(isNarrow && c.isWideOnly));
  const ordered = isNarrow ? [first, ...rest.filter(c => c.isFirstOnPhone), ...rest.filter(c => !c.isFirstOnPhone)] : [first, ...rest];
  const shown: TableColumn<T & Cells>[] = ordered
    .map(c => ({key: c.key, header: c.header, renderCell: c.cell, align: c.end ? 'end' : undefined, width: proportional(c.width / 100, {minWidth: c.width})}));
  return (
    <Card padding={2}>
      <Table<T & Cells> density="compact" data={rows as (T & Cells)[]} idKey="key" columns={shown} />
    </Card>
  );
}
