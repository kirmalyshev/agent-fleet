import {Text} from '@astryxdesign/core/Text';

/** A long name wraps: nothing is cut off, and a phone has no hover to show the rest. */
export function Name({children, color = 'secondary'}: {children: string; color?: 'primary' | 'secondary'}) {
  return (
    <Text type="code" color={color} display="block" wordBreak="break-word">
      {children}
    </Text>
  );
}
