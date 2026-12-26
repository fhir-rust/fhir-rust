// Mapping between vendored content files and site routes.
// Content paths are always relative to content/, e.g. "doc/storage-model.md".

import { ORG_OPENEHR, REPOSITORY, REPO_OPENEHR } from './site.js';

/** Resolve `href` (as written inside `fromFile`) to a content path. */
export function contentPath(href, fromFile) {
	const from = fromFile.includes('/') ? fromFile.slice(0, fromFile.lastIndexOf('/')) : '';
	const segments = href.startsWith('/')
		? href.slice(1).split('/')
		: [...from.split('/'), ...href.split('/')];
	const out = [];
	for (const segment of segments) {
		if (segment === '' || segment === '.') continue;
		if (segment === '..') out.pop();
		else out.push(segment);
	}
	return out.join('/');
}

/** Site route for a content path, or null when the file is not published. */
export function routeFor(path) {
	switch (path) {
		// The hub at "/" is this site's own page, so the repository README —
		// which is the project's own five-minute introduction — gets its own
		// route rather than competing with it.
		case 'README.md':
			return '/overview/';
		// The documentation index: every entry point in the repository.
		case 'index.md':
			return '/docs/';
		// doc/index.md is the narrower "learning material" index, one level in.
		case 'doc/index.md':
			return '/docs/guides/';
		// The four-family specification root: which spec governs which code.
		case 'spec/index.md':
			return '/specs/';
		case 'spec/publishing.md':
			return '/specs/publishing/';
		// The fourteen single-topic cross-family specs spec/index.md itself links
		// to. Same /specs/<slug>/ shape as spec/publishing.md above, added
		// once the sync script started vendoring them (they'd accumulated for
		// weeks with no route here, so spec/index.md's own links fell back to
		// a GitHub URL instead of staying on this site).
		case 'spec/agent-skills/index.md':
			return '/specs/agent-skills/';
		case 'spec/agents-directory-name-is-lowercase/index.md':
			return '/specs/agents-directory-name-is-lowercase/';
		case 'spec/containerization-with-podman/index.md':
			return '/specs/containerization-with-podman/';
		case 'spec/dependabot/index.md':
			return '/specs/dependabot/';
		case 'spec/free-open-source-funding/index.md':
			return '/specs/free-open-source-funding/';
		case 'spec/git-tags-name-published-versions/index.md':
			return '/specs/git-tags-name-published-versions/';
		case 'spec/hl7-trademarks-fair-use/index.md':
			return '/specs/hl7-trademarks-fair-use/';
		case 'spec/licenses/index.md':
			return '/specs/licenses/';
		case 'spec/llms-json-and-llms-txt/index.md':
			return '/specs/llms-json-and-llms-txt/';
		case 'spec/monorepo-github-pages/index.md':
			return '/specs/monorepo-github-pages/';
		case 'spec/node-current-version/index.md':
			return '/specs/node-current-version/';
		case 'spec/post-quantum-cryptography/index.md':
			return '/specs/post-quantum-cryptography/';
		case 'spec/professionalization/index.md':
			return '/specs/professionalization/';
		case 'spec/rust-checked-arithmetic/index.md':
			return '/specs/rust-checked-arithmetic/';
		case 'spec/rust-msrv-n-minus-2/index.md':
			return '/specs/rust-msrv-n-minus-2/';
		case 'spec/serde-json-float-roundtrip-arbitrary-precision/index.md':
			return '/specs/serde-json-float-roundtrip-arbitrary-precision/';
		case 'spec/special-files-for-public-repos/index.md':
			return '/specs/special-files-for-public-repos/';
		case 'spec/tests/optimizations/index.md':
			return '/specs/tests-optimizations/';
		case 'spec/trusted-publishing/index.md':
			return '/specs/trusted-publishing/';
		// The database core keeps the routes it always had: /spec/… predates
		// the monorepo merge and is linked from outside this site.
		case 'spec/databases/index.md':
			return '/spec/';
		// The status document to trust. It earns a top-level route because it
		// is the thing a reader choosing a port actually needs.
		case 'spec/databases/conformance-matrix.md':
			return '/conformance/';
		// The model family: the crate README is the landing page, its spec a
		// tree below it.
		case 'fhir/README.md':
			return '/model/';
		case 'fhir/spec/index.md':
			return '/model/spec/';
		case 'fhir/spec/README.md':
			return '/model/spec/about/';
		// The model's companions: fake test data, and the `fhir` command.
		case 'fhir/fhir-fake/README.md':
			return '/model/fake/';
		case 'fhir/fhir-cli/README.md':
			return '/model/cli/';
		// The HTTP surface and the shared persistence core.
		case 'fhir-axum/README.md':
			return '/server/';
		case 'fhir-axum/spec/index.md':
			return '/server/spec/';
		case 'fhir-store/README.md':
			return '/store/';
		case 'examples/index.md':
			return '/examples/';
	}
	const doc = /^doc\/([\w.-]+)\.md$/.exec(path);
	if (doc) return `/docs/${doc[1]}/`;
	const spec = /^spec\/databases\/([\w.-]+)\.md$/.exec(path);
	if (spec) return `/spec/${spec[1]}/`;
	const model = /^fhir\/spec\/([\w.-]+)\.md$/.exec(path);
	if (model) return `/model/spec/${model[1]}/`;
	const server = /^fhir-axum\/spec\/([\w.-]+)\.md$/.exec(path);
	if (server) return `/server/spec/${server[1]}/`;
	const example = /^examples\/([\w.-]+)\.md$/.exec(path);
	if (example) return `/examples/${example[1]}/`;
	return null;
}

// Unpublished paths still deserve a working link. Everything the synced
// documents reference lives in one of two repositories; send readers there
// rather than leaving a relative href that 404s on this site.
const looksLikeFile = (path) => /\.[a-z0-9]+$/i.test(path);

const blobOrTree = (repo, path) =>
	path ? `${repo}/${looksLikeFile(path) ? 'blob' : 'tree'}/main/${path}` : repo;

/** GitHub URL for a content path this site does not publish. */
export function sourceUrl(path) {
	// The openEHR family is a separate workspace. Its `openehr` crate is a
	// repository of its own, so `openehr/spec/index.md` is `spec/index.md`
	// there; the rest of that family is unpublished and gets the org page.
	if (path === 'openehr' || path.startsWith('openehr/')) {
		return blobOrTree(REPO_OPENEHR, path.slice('openehr/'.length));
	}
	if (path.startsWith('openehr')) return ORG_OPENEHR;
	return blobOrTree(REPOSITORY, path);
}

/** Rewrite a Markdown link into a site link, leaving external links untouched. */
export function rewriteHref(href, fromFile) {
	if (!href) return href;
	if (/^[a-z][a-z0-9+.-]*:/i.test(href) || href.startsWith('//') || href.startsWith('#'))
		return href;
	const hashAt = href.indexOf('#');
	const hash = hashAt === -1 ? '' : href.slice(hashAt);
	const target = hashAt === -1 ? href : href.slice(0, hashAt);
	if (!target) return href;
	const path = contentPath(target, fromFile);
	const route = routeFor(path);
	// The fragment survives either way: GitHub slugs Markdown headings with the
	// same algorithm github-slugger implements, so the anchor lands there too.
	return (route ?? sourceUrl(path)) + hash;
}
