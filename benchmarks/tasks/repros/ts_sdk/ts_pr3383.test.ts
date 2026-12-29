import { describe, expect, it } from 'vitest';

import { UriTemplate } from '../../src/shared/uriTemplate';

describe('eval_ts_pr3383_uri_template_multi_var', () => {
    it.each([
        ['{a,b,c}', 'x,y,z', { a: 'x', b: 'y', c: 'z' }],
        ['{a,b,c}', 'x,y', { a: 'x', b: 'y' }],
        ['{a,b}/{c}', 'x/z', { a: 'x', c: 'z' }],
        ['{a,b}{?q}', 'x,y?q=z', { a: 'x', b: 'y', q: 'z' }],
        ['{a,b},{c*}', 'x,y,z', { a: 'x', c: ['y', 'z'] }],
        ['{a,b}', 'x,', { a: 'x', b: '' }],
        ['{a,b,c}', 'x,,z', { a: 'x', b: '', c: 'z' }],
        ['{a,b}', ',y', null],
        ['{a,b}', 'x,y,z', null],
        ['{a,b}', 'x/y', null],
        ['{+a,b}', 'x/y,z', { a: 'x/y,z' }],
        ['{a*,b}', 'x,y,z', { a: ['x', 'y', 'z'] }]
    ])('should match multi-variable %s against %s as %j', (template, uri, expected) => {
        expect(new UriTemplate(template).match(uri)).toStrictEqual(expected);
    });

    it('should keep an expanded value that contains a comma in one variable', () => {
        const template = new UriTemplate('/users/{id,format}');
        expect(template.match(template.expand({ id: 'Doe,John' }))).toStrictEqual({ id: 'Doe%2CJohn' });
        expect(new UriTemplate('{+a,b}').expand({ a: 'x,y', b: 'z' })).toBe('x,y,z');
    });
});
