// Shared Markdown renderer + XSS-safe DOM injector.
// Follows the `sanitize-untrusted-html` pattern: prefers the native
// Element.prototype.setHTML Sanitizer API when supported and dynamically
// imports DOMPurify with matching strict options otherwise.

import { Marked, type Tokens } from 'marked';
import hljs from 'highlight.js/lib/core';
import rust from 'highlight.js/lib/languages/rust';
import python from 'highlight.js/lib/languages/python';
import javascript from 'highlight.js/lib/languages/javascript';
import typescript from 'highlight.js/lib/languages/typescript';
import json from 'highlight.js/lib/languages/json';
import bash from 'highlight.js/lib/languages/bash';
import xml from 'highlight.js/lib/languages/xml';
import css from 'highlight.js/lib/languages/css';
import yaml from 'highlight.js/lib/languages/yaml';
import ini from 'highlight.js/lib/languages/ini';
import markdownLang from 'highlight.js/lib/languages/markdown';
import sql from 'highlight.js/lib/languages/sql';
import diff from 'highlight.js/lib/languages/diff';
import plaintext from 'highlight.js/lib/languages/plaintext';
import 'highlight.js/styles/github-dark.min.css';
import type { ActionReturn } from 'svelte/action';

hljs.registerLanguage('rust', rust);
hljs.registerLanguage('rs', rust);
hljs.registerLanguage('python', python);
hljs.registerLanguage('py', python);
hljs.registerLanguage('javascript', javascript);
hljs.registerLanguage('js', javascript);
hljs.registerLanguage('typescript', typescript);
hljs.registerLanguage('ts', typescript);
hljs.registerLanguage('json', json);
hljs.registerLanguage('bash', bash);
hljs.registerLanguage('sh', bash);
hljs.registerLanguage('shell', bash);
hljs.registerLanguage('html', xml);
hljs.registerLanguage('xml', xml);
hljs.registerLanguage('css', css);
hljs.registerLanguage('yaml', yaml);
hljs.registerLanguage('yml', yaml);
hljs.registerLanguage('toml', ini);
hljs.registerLanguage('ini', ini);
hljs.registerLanguage('markdown', markdownLang);
hljs.registerLanguage('md', markdownLang);
hljs.registerLanguage('sql', sql);
hljs.registerLanguage('diff', diff);
hljs.registerLanguage('plaintext', plaintext);
hljs.registerLanguage('text', plaintext);

const SAFE_ELEMENTS = [
	'p',
	'br',
	'hr',
	'h1',
	'h2',
	'h3',
	'h4',
	'h5',
	'h6',
	'strong',
	'b',
	'em',
	'i',
	'del',
	's',
	'code',
	'pre',
	'span',
	'blockquote',
	'ul',
	'ol',
	'li',
	'a',
	'table',
	'thead',
	'tbody',
	'tr',
	'th',
	'td'
];

const SAFE_ATTRIBUTES = ['class', 'href', 'title', 'target', 'rel'];

interface SanitizerCapableElement extends HTMLElement {
	setHTML(
		input: string,
		options?: { sanitizer?: { elements?: string[]; attributes?: string[] } }
	): void;
}

type DomPurifyApi = {
	sanitize(
		dirty: string,
		cfg: {
			ALLOWED_TAGS: string[];
			ALLOWED_ATTR: string[];
			ALLOW_ARIA_ATTR: boolean;
			ALLOW_DATA_ATTR: boolean;
			KEEP_CONTENT: boolean;
		}
	): string;
};

let domPurifyPromise: Promise<DomPurifyApi> | null = null;

function loadDomPurify(): Promise<DomPurifyApi> {
	domPurifyPromise ??= import('dompurify').then((mod) => (mod.default ?? mod) as DomPurifyApi);
	return domPurifyPromise;
}

function escapeHtml(s: string): string {
	return s
		.replace(/&/g, '&amp;')
		.replace(/</g, '&lt;')
		.replace(/>/g, '&gt;')
		.replace(/"/g, '&quot;')
		.replace(/'/g, '&#39;');
}

const md = new Marked({
	gfm: true,
	breaks: true,
	renderer: {
		code(token: Tokens.Code): string {
			const lang = (token.lang ?? '').trim().toLowerCase();
			const code = token.text;
			if (lang && hljs.getLanguage(lang)) {
				try {
					const out = hljs.highlight(code, { language: lang, ignoreIllegals: true });
					return `<pre><code class="hljs language-${lang}">${out.value}</code></pre>`;
				} catch {
					// fall through to escaped text
				}
			}
			return `<pre><code>${escapeHtml(code)}</code></pre>`;
		}
	}
});

/** Render Markdown source into HTML ready for `use:safeHtml`. */
export function renderMarkdownRaw(src: string): string {
	if (!src) return '';
	return md.parse(src, { async: false }) as string;
}

/**
 * Svelte action that safely injects sanitized HTML into an element via
 * native `Element.prototype.setHTML()` or lazy-loaded `DOMPurify`.
 */
export function safeHtml(node: HTMLElement, rawHtml: string): ActionReturn<string> {
	let seq = 0;

	async function apply(html: string) {
		const currentSeq = ++seq;
		if (typeof window === 'undefined') return;
		if (!html) {
			node.textContent = '';
			return;
		}
		if ('setHTML' in Element.prototype) {
			(node as SanitizerCapableElement).setHTML(html, {
				sanitizer: { elements: SAFE_ELEMENTS, attributes: SAFE_ATTRIBUTES }
			});
			return;
		}
		const purifier = await loadDomPurify();
		if (currentSeq !== seq) return;
		node.innerHTML = purifier.sanitize(html, {
			ALLOWED_TAGS: [...SAFE_ELEMENTS, '#text'],
			ALLOWED_ATTR: SAFE_ATTRIBUTES,
			ALLOW_ARIA_ATTR: false,
			ALLOW_DATA_ATTR: false,
			KEEP_CONTENT: false
		});
	}

	void apply(rawHtml);

	return {
		update(nextHtml: string) {
			void apply(nextHtml);
		},
		destroy() {
			seq += 1;
		}
	};
}
