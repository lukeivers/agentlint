import { createRequire } from 'node:module';
import path from 'node:path';

// Resolve plugins from common/eslint-config so pnpm strict isolation works
const cfgDir = path.resolve(process.cwd(), 'common/eslint-config');
const req = createRequire(path.join(cfgDir, 'package.json'));

const simpleImportSort = req('eslint-plugin-simple-import-sort');
const unicorn = req('eslint-plugin-unicorn');
const tseslint = req('typescript-eslint');
const importPlugin = req('eslint-plugin-import');

export default [
    {
        ignores: ['**/spec.types.2025-11-25.ts', '**/spec.types.2026-07-28.ts']
    },
    {
        files: ['**/*.ts', '**/*.tsx', '**/*.mts', '**/*.cts'],
        linterOptions: {
            reportUnusedDisableDirectives: 'off'
        },
        languageOptions: {
            parser: tseslint.parser,
            parserOptions: {
                ecmaVersion: 'latest',
                sourceType: 'module'
            }
        },
        plugins: {
            '@typescript-eslint': tseslint.plugin,
            import: importPlugin.default ?? importPlugin,
            'simple-import-sort': simpleImportSort.default ?? simpleImportSort,
            unicorn: unicorn.default ?? unicorn
        },
        rules: {
            'max-len': ['error', { code: 80, ignoreUrls: true, ignoreRegExpLiterals: true }],
            'max-lines-per-function': ['error', { max: 50, skipBlankLines: true, skipComments: true }],
            complexity: ['error', 10],
            'max-depth': ['error', 3],
            'simple-import-sort/imports': 'error',
            'simple-import-sort/exports': 'error',
            'unicorn/prefer-ternary': 'error',
            'unicorn/no-negated-condition': 'error'
        }
    },
    {
        // Fair mainstream test-file exemption: describe() blocks routinely exceed 50 lines
        files: ['**/*.test.ts', '**/*.test.tsx', '**/test/**'],
        rules: {
            'max-lines-per-function': 'off',
            complexity: 'off'
        }
    }
];
