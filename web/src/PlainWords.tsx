import {Code} from '@astryxdesign/core/CodeBlock';
import {formatted} from './command.ts';
import {codeParts} from './findings.ts';

/** Words with their `code`, and any command in them (#1992), set as code. */
export function PlainWords({text}: {text: string}) {
  return <>{codeParts(formatted(text, true).words).map((part, index) => (index % 2 ? <Code key={index}>{part}</Code> : part))}</>;
}
