/**
 * @type {import('next').NextConfig}
 */
export default {
  // `next dev` writes an AGENTS.md and a CLAUDE.md into this directory on
  // every start, addressed to whoever reads them. This is a fixture for
  // checking jiyu, not a project anyone develops in, so the files would only
  // be noise in the repository and a diff to discard after every run.
  agentRules: false,
};
