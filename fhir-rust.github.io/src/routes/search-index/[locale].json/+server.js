import { error } from '@sveltejs/kit';
import { document, routes } from '#lib/docs.js';

export const prerender = true;

/** Supported locales for split per-locale search indexes. */
const LOCALES = ['en'];

export function entries() {
	return LOCALES.map((locale) => ({ locale }));
}

export function GET({ params }) {
	if (!LOCALES.includes(params.locale)) {
		error(404, `No search index for locale ${params.locale}`);
	}

	const documents = routes()
		.map(({ route }) => document(route))
		.filter((doc) => doc !== null)
		.map((doc) => ({
			route: doc.route,
			title: doc.title,
			section: doc.section,
			summary: doc.summary,
			headings: doc.headings.map((h) => h.text)
		}));

	return new Response(
		JSON.stringify({
			locale: params.locale,
			generatedFrom: 'content',
			count: documents.length,
			documents
		}),
		{
			headers: { 'content-type': 'application/json; charset=utf-8' }
		}
	);
}
