import {Code} from '@astryxdesign/core/CodeBlock';
import {codeParts} from './findings.ts';

/** Words from `FINDING_PLAIN`, their `code` as code. */
export function PlainWords({text}: {text: string}) {
  return <>{codeParts(text).map((part, index) => (index % 2 ? <Code key={index}>{part}</Code> : part))}</>;
}
