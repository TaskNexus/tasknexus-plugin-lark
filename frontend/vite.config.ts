import { fileURLToPath, URL } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import postcss from 'postcss'
import type { Plugin } from 'vite'
import { defineConfig } from 'vitest/config'

const SHARED_MODULES = [
  'react',
  'react/jsx-runtime',
  'react-dom',
  'react-router',
  '@tanstack/react-query',
  'react-i18next',
  'i18next',
  'zustand',
  '@tasknexus/plugin-sdk',
]

const SHARED_MODULE_SET = new Set(SHARED_MODULES)

function rewriteSharedHostImports(): Plugin {
  const importStatementPattern =
    /^\s*import\s+([\s\S]*?)\s+from\s+['"]([^'"]+)['"]\s*;?\s*$/gm

  return {
    name: 'tasknexus-shared-host-imports',
    renderChunk(code) {
      let counter = 0
      const transformed = code.replace(importStatementPattern, (fullMatch, clause, specifier) => {
        if (!SHARED_MODULE_SET.has(specifier)) {
          return fullMatch
        }
        const sharedVar = `__tn_shared_${counter++}`
        const lines = [
          `const ${sharedVar} = globalThis.__TASKNEXUS_SHARED__?.[${JSON.stringify(specifier)}];`,
          `if (!${sharedVar}) { throw new Error("TaskNexus 宿主共享模块未初始化: " + ${JSON.stringify(specifier)}); }`,
        ]
        const trimmed = String(clause).trim()

        if (trimmed.startsWith('* as ')) {
          const nsName = trimmed.slice(5).trim()
          lines.push(`const ${nsName} = ${sharedVar};`)
          return lines.join('\n')
        }

        const braceIndex = trimmed.indexOf('{')
        if (braceIndex === -1) {
          lines.push(
            `const ${trimmed} = (${sharedVar} && "default" in ${sharedVar}) ? ${sharedVar}.default : ${sharedVar};`,
          )
          return lines.join('\n')
        }

        const beforeBrace = trimmed.slice(0, braceIndex).replace(/,\s*$/, '').trim()
        const insideBrace = trimmed.slice(braceIndex + 1, trimmed.lastIndexOf('}')).trim()

        if (beforeBrace) {
          lines.push(
            `const ${beforeBrace} = (${sharedVar} && "default" in ${sharedVar}) ? ${sharedVar}.default : ${sharedVar};`,
          )
        }

        if (insideBrace) {
          const destructured = insideBrace
            .split(',')
            .map((part) => part.trim())
            .filter(Boolean)
            .map((part) => {
              const asMatch = /^(.+?)\s+as\s+(.+)$/.exec(part)
              if (asMatch) {
                return `${asMatch[1].trim()}: ${asMatch[2].trim()}`
              }
              return part
            })
            .join(', ')
          lines.push(`const { ${destructured} } = ${sharedVar};`)
        }

        return lines.join('\n')
      })

      return { code: transformed, map: null }
    },
  }
}

function isVariantSelector(selector: string): boolean {
  return (
    selector.includes(':hover') ||
    selector.includes(':focus') ||
    selector.includes(':active') ||
    selector.includes(':disabled') ||
    selector.includes('[data-theme') ||
    selector.includes('[aria-') ||
    selector.includes('[data-') ||
    selector.includes('.group')
  )
}

function containsVariantRule(node: postcss.ChildNode): boolean {
  if (node.type === 'rule') {
    return isVariantSelector(node.selector)
  }
  if (node.type === 'atrule') {
    if (node.name === 'media') {
      return true
    }
    let hasVariant = false
    node.walkRules((rule) => {
      if (isVariantSelector(rule.selector)) {
        hasVariant = true
      }
    })
    return hasVariant
  }
  return false
}

function splitPluginCssLayers(): Plugin {
  return {
    name: 'tasknexus-plugin-css-layers',
    enforce: 'post',
    generateBundle(_options, bundle) {
      for (const asset of Object.values(bundle)) {
        if (asset.type !== 'asset' || !asset.fileName.endsWith('.css')) {
          continue
        }
        const source = typeof asset.source === 'string' ? asset.source : asset.source.toString()
        const root = postcss.parse(source)
        const baseLayer = postcss.atRule({ name: 'layer', params: 'components' })
        const variantLayer = postcss.atRule({ name: 'layer', params: 'utilities' })
        const preservedNodes: postcss.ChildNode[] = []

        for (const child of [...root.nodes]) {
          if (
            child.type === 'atrule' &&
            (child.name === 'property' ||
              child.name === 'keyframes' ||
              (child.name === 'layer' && child.params.trim() === 'properties'))
          ) {
            preservedNodes.push(child.clone())
            continue
          }
          if (child.type === 'atrule' && child.name === 'layer' && child.params.trim() === 'utilities') {
            for (const item of child.nodes) {
              if (containsVariantRule(item)) {
                variantLayer.append(item.clone())
              } else {
                baseLayer.append(item.clone())
              }
            }
            continue
          }
          if (containsVariantRule(child)) {
            variantLayer.append(child.clone())
          } else {
            baseLayer.append(child.clone())
          }
        }

        const outputRoot = postcss.root()
        for (const node of preservedNodes) {
          outputRoot.append(node)
        }
        if (baseLayer.nodes.length > 0) {
          outputRoot.append(baseLayer)
        }
        if (variantLayer.nodes.length > 0) {
          outputRoot.append(variantLayer)
        }
        asset.source = outputRoot.toString()
      }
    },
  }
}

export default defineConfig(({ mode }) => ({
  plugins: [react(), tailwindcss(), rewriteSharedHostImports(), splitPluginCssLayers()],
  resolve: {
    preserveSymlinks: true,
    dedupe: [
      'react',
      'react-dom',
      'react-router',
      '@tanstack/react-query',
      'i18next',
      'react-i18next',
      'zustand',
    ],
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
      ...(mode === 'test'
        ? {
            '@tasknexus/plugin-sdk': fileURLToPath(
              new URL('./src/test/plugin-sdk-mock.ts', import.meta.url),
            ),
          }
        : {}),
    },
  },
  ...(mode !== 'test'
    ? {
        define: {
          'process.env.NODE_ENV': JSON.stringify('production'),
        },
      }
    : {}),
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    cssCodeSplit: false,
    lib: {
      entry: fileURLToPath(new URL('./src/index.tsx', import.meta.url)),
      formats: ['es'],
      fileName: () => 'index.js',
    },
    rollupOptions: {
      external: (id) => SHARED_MODULE_SET.has(id),
      output: {
        inlineDynamicImports: true,
        assetFileNames: (assetInfo) => {
          if (assetInfo.name && assetInfo.name.endsWith('.css')) {
            return 'style.css'
          }
          return 'assets/[name]-[hash][extname]'
        },
      },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    include: ['src/**/*.test.{ts,tsx}'],
  },
}))
