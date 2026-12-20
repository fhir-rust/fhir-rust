/**
 * Serialize a Schema.org JSON-LD object safely for embedding inside a
 * `<script type="application/ld+json">` tag.
 *
 * Escapes `<` so untrusted text cannot close the enclosing script element.
 *
 * @param {unknown} data
 * @returns {string}
 */
export function jsonLdScript(data) {
	const json = JSON.stringify(data).replace(/</g, '\\u003c');
	return `<script type="application/ld+json">${json}</script>`;
}
