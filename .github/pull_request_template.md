# Objective

- Describe the objective or issue this PR addresses.
- If you're fixing a specific issue, use "Fixes #X" for each issue as [described in the GitHub docs](https://docs.github.com/en/issues/tracking-your-work-with-issues/using-issues/linking-a-pull-request-to-an-issue#linking-a-pull-request-to-an-issue-using-a-keyword).

## Solution

- Describe the solution used to achieve the objective above.

## Change Type

- [ ] Feature - new user-facing behavior
- [ ] Fix - bug fix or regression repair
- [ ] Refactor - behavior-neutral restructuring
- [ ] Chore - build, CI, tooling or dependency updates
- [ ] Docs - documentation only

## Testing

- Did you test these changes? If so, how?
- Are there any parts that need more testing?
- How can other people (reviewers) test your changes? Is there anything specific they need to know?
- If relevant, what platforms did you test these changes on, and are there any important ones you can't test?

## Self-Review Checklist:

- [ ] I've reviewed my own diff for quality, security, and reliability
- [ ] Unsafe blocks (if any) have justifying comments
- [ ] The content follows Wu's existing UI conventions and the [icon guidelines](../blob/main/crates/icons/README.md)
- [ ] User-facing changes have an entry under Unreleased in [.github/release/CHANGELOG.md](../blob/main/.github/release/CHANGELOG.md)
- [ ] Tests cover the new/changed behavior
- [ ] Performance impact has been considered and is acceptable
- [ ] CI is wired in: the change is covered by an existing or new `pr-checks` job, and the relevant checks are green
- [ ] The commands I ran locally and their results are listed in the Testing section above

## Showcase

> This section is optional. If this PR does not include a visual change or does not add a new user-facing feature, you can delete this section.

- Help others understand the result of this PR by showcasing your awesome work!
- If this PR includes a visual change, consider adding a screenshot, GIF, or video
  - A before/after comparison is very useful for changes to existing features!

While a showcase should aim to be brief and digestible, you can use a toggleable section to save space on longer showcases:

<details>
  <summary>Click to view showcase</summary>

My super cool demos here

</details>

---

Release Notes:

- N/A or Added/Fixed/Improved ...
