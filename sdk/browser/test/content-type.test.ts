import { describe, expect, it } from 'vitest';
import { assertPlainUtf8ContentType } from './content-type';

describe('plain UTF-8 Content-Type assertion', () => {
  it.each([
    'text/plain',
    'text/plain;charset=UTF-8',
    'text/plain;charset=utf-8',
    'TEXT/PLAIN;CHARSET=UtF-8',
    'text/plain; charset="UTF-8"',
    ' text/plain ; charset = utf-8\t',
  ])('accepts equivalent media type and charset: %s', contentType => {
    expect(() => assertPlainUtf8ContentType(contentType)).not.toThrow();
  });

  it.each([
    undefined,
    '',
    'application/json;charset=utf-8',
    'text/plain;charset=us-ascii',
    'text/plain;encoding=utf-8',
    'text/plain;charset=',
    'text/plain;charset=utf-8;format=flowed',
    'text/plain;charset=utf-8;charset=UTF-8',
    'text/plain;charset=utf-8;',
    'text/plain;;charset=utf-8',
    'text/plain;charset=utf-8,application/json',
    'text/plain;charset="utf-8',
    'text/plain;charset=utf-8\n',
  ])('rejects missing or different metadata: %s', contentType => {
    expect(() => assertPlainUtf8ContentType(contentType)).toThrow('Expected text/plain with optional charset=utf-8');
  });
});
