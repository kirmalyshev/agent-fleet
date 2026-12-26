// Dense data is rows: one table in a panel, scrolling inside itself when it has to.
import {Fragment, type ReactNode} from 'react';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {pixel, proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Text} from '@astryxdesign/core/Text';
import {useGrowing} from '../useGrowing.ts';

export type Cells = Record<string, unknown>;
export type Column<T> = {key: string; header: string; width: number; cell: (row: T) => ReactNode; end?: boolean; isWideOnly?: boolean; isFirstOnPhone?: boolean; isPhoneOnly?: boolean; phoneWidth?: number; /** Exactly this wide: the others take what is left. */ isFixed?: boolean};

/** A piece this short fits the narrowest column a name has, so it is never split. A wide column says its own. */
const WHOLE = 12;

/** Text with names in it: it may break after `/` and `:` and at a space, and a short piece stays whole. */
const pieces = (text: string, type: 'code' | 'supporting', whole = WHOLE) =>
  text.split(/(?<=[/:])|(\s+)/).filter(Boolean).map((part, index) => (
    <Fragment key={index}>
      {part.length <= whole && part.trim() ? (
        <Text type={type} color={type === 'supporting' ? 'secondary' : undefined} textWrap="nowrap">
          {part}
        </Text>
      ) : (
        part
      )}
      {/[/:]$/.test(part) && <wbr />}
    </Fragment>
  ));

export const Words = ({children, whole}: {children: string; whole?: number}) => <Text type="code" wordBreak="break-word">{pieces(children, 'code', whole)}</Text>;
/** `Dim`, for a line that carries names. */
export const DimWords = ({children}: {children: string}) => <Text type="supporting" color="secondary" wordBreak="break-word">{pieces(children, 'supporting')}</Text>;
export const Plain = ({children}: {children: ReactNode}) => <Text type="supporting" hasTabularNumbers>{children}</Text>;
export const Dim = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" wordBreak="break-word">{children}</Text>;

/** `empty` is the tab's own two lines; a filter that matches nothing has its own. */
export function Sheet<T extends {key: string}>({rows, columns, filter, empty, isWhole, isRoomy, foot}: {rows: T[]; columns: Column<T>[]; filter: string; empty?: [string, string]; isWhole?: boolean; /** Higher rows, to the card's edge. */ isRoomy?: boolean; /** Lines inside the card, under the rows. */ foot?: ReactNode}) {
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const drawn = useGrowing(rows.length, undefined, isWhole);
  if (!rows.length) {
    const [title, description] = filter.trim() ? ['Nothing matches the filter', 'Clear the filter to see everything.'] : (empty ?? ['Nothing here', '']);
    return <EmptyState headingLevel={2} isCompact title={title} description={description} />;
  }
  // A phone leaves out the wide-only columns and shows the marked ones beside the first.
  const [first, ...rest] = columns.filter(c => !(isNarrow ? c.isWideOnly : c.isPhoneOnly));
  const ordered = isNarrow ? [first, ...rest.filter(c => c.isFirstOnPhone), ...rest.filter(c => !c.isFirstOnPhone)] : [first, ...rest];
  const shown: TableColumn<T & Cells>[] = ordered
    .map(c => {
      const width = (isNarrow && c.phoneWidth) || c.width;
      return {key: c.key, header: c.header, renderCell: c.cell, align: c.end ? 'end' : undefined, width: c.isFixed ? pixel(width) : proportional(width / 100, {minWidth: width})};
    });
  return (
    <Card padding={isRoomy ? 0 : 2}>
      <Table<T & Cells> density={isRoomy ? 'balanced' : 'compact'} verticalAlign="top" data={rows.slice(0, drawn) as (T & Cells)[]} idKey="key" columns={shown} />
      {foot}
    </Card>
  );
}
