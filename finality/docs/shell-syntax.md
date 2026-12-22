# Shell-like syntax foundation

`finality-shell` is an internal, pure parser, not an interpreter. It does not execute commands, access files, or expose an API to players. Its AST is not a security authorization mechanism. Redirection targets are literal strings; any future execution design must separately define and constrain all effects.

The accepted language is one nonempty pipeline of commands separated by `|`. A command has one or more words (the first is its name), plus zero or more `<`, `>` or `>>` redirections, each followed by a word. Redirections may be interspersed with words; their relative order is retained. Only spaces and tabs separate tokens. Single quotes preserve literal content. Double quotes preserve literal content but reject backslash, `$` and backticks. Outside quotes, backslash quotes the next character. Adjacent quoted and unquoted fragments form one word, including empty quoted words. There is no expansion, globbing, comment, variable, substitution, list, background job, descriptor redirection, here-document, or multiline syntax. Unsupported metacharacters must be quoted or escaped to be literal. Newlines, carriage returns and NUL are rejected even in quotes or escapes. The language intentionally differs from Bash; do not treat successful parsing as Bash compatibility.

Inputs are limited to 8192 UTF-8 bytes and 256 lexical tokens. Errors include a byte offset; malformed input is rejected rather than recovered. No filesystem or host process operations are provided.

## Capability-injected execution

`finality-shell::execute` provides a synchronous, buffered pipeline runner. The caller
supplies command dispatch through `Commands`; the crate supplies no commands, host
process, filesystem, world, or persistence access. Input and each stage's stdout are
limited to 64 KiB, as is stderr accumulated across the pipeline. There are at most
32 stages, 256 words, and 8192 total word bytes, including for manually constructed
ASTs. Structural validation precedes dispatch; redirections are currently rejected
rather than interpreted. Nonzero command statuses do not stop later stages, and all
statuses are returned. Dispatch failures or output overflow stop execution without
rolling back earlier side effects. No partial output is returned on failure.

This is not streaming or concurrent shell execution, and it provides no timeout,
cancellation, isolation, or resource limits inside the supplied capability. Callers
must enforce those separately; a capability can allocate freely or fail to return.

Control characters are rejected in words in all contexts, including quoted and
backslash-escaped text. A tab is accepted only as unquoted whitespace separating
syntax, not as a literal word character. Numeric file-descriptor prefixes such as
`2>out` are rejected; quoted or escaped numeric words such as `'2'>out` are ordinary
arguments followed by a redirection.
