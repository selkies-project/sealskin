import { nodeTypes } from '@mdx-js/mdx';
import { defineConfig } from 'fumadocs-mdx/config';
import rehypeRaw from 'rehype-raw';
import { remarkDocsCompat } from './lib/remark-docs-compat';

export default defineConfig({
  mdxOptions: {
    remarkPlugins: (plugins) => [remarkDocsCompat, ...plugins],
    // Images render as a plain <img> (components/mdx.tsx), which needs no
    // dimensions: asking a badge's host for them lets it fail the build.
    remarkImageOptions: { external: false },
    // Pages are plain Markdown, where inline HTML is a string rather than a
    // component. Without this the <details> blocks in the FAQ would be dropped.
    remarkRehypeOptions: { allowDangerousHtml: true },
    rehypePlugins: (plugins) => [[rehypeRaw, { passThrough: nodeTypes }], ...plugins],
  },
});
