# 0001 — Runtime Rust et distribution native Herdr

Décision de distribution acceptée le 10 décembre 2026 ([Issue #28](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/28)), mise à jour le 30 décembre 2026 : distribution native Herdr unique, retrait de la CI macOS et de la chaîne de publication npm ([Issue #35](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/35)).

## Décision

Herdr installe le plugin depuis un tag Git de version et compile le binaire Rust localement. Les commandes `[[build]]` utilisent `rust-toolchain.toml` et `Cargo.lock` pour produire `bin/herdr-worktree-cleanup` sur macOS ARM64. Le manifeste associe ce binaire à l’identifiant `dotfiles.worktree-cleanup` et à l’événement `workspace.closed`, avec `min_herdr_version = "0.9.3"`. Le chantier porte sur la distribution du handler de la décision initiale.

```sh
herdr plugin install SebastienElet/herdr-worktree-cleanup --ref refs/tags/vX.Y.Z --yes
```

Le Makefile de `dotfiles` épingle ce tag pour ce plugin, dans le cadre de l’exception acceptée avec l’option A. Le Brewfile fournit Rustup et Stow déploie les configurations. Herdr gère les fichiers du plugin. [Makefile et Brewfile de dotfiles](https://github.com/SebastienElet/dotfiles/tree/06c7d3b5bdac02d75367a4b80be26dad81384428) · [Règle générale d’épinglage](https://github.com/SebastienElet/dotfiles/blob/06c7d3b5bdac02d75367a4b80be26dad81384428/docs/adr/002-homebrew-source-unique.md)

Pour changer de version ou revenir à un tag précédent, relancer `plugin install` avec le tag voulu. Herdr 0.9.3 assure les mises à jour par réinstallation. Sur 0.9.5, `plugin update` relit le tag enregistré et saute la compilation si le commit est identique. `plugin list --json` permet de vérifier le tag et le commit résolu. `plugin uninstall dotfiles.worktree-cleanup` désenregistre le plugin natif. [Herdr 0.9.3](https://github.com/herdrdev/herdr/blob/v0.9.3/docs/next/website/src/content/docs/plugins.mdx#install-and-link) · [Herdr 0.9.5](https://github.com/herdrdev/herdr/blob/v0.9.5/docs/next/website/src/content/docs/plugins.mdx#install-and-link)

## Évaluation

Sur macOS 27.2.1 ARM64, Herdr 0.9.3 et 0.9.5 ont compilé et installé le handler depuis `refs/tags/v1.0.4` dans un dépôt Git local de test. Chaque version a enregistré le tag et le commit attendus. Sur 0.9.5, un autre essai a réussi avec un cache Cargo vide. Une mise à jour de branche dont la compilation échouait a conservé la révision active. Au commit `047704c` sur GitHub, Herdr enregistre le plugin mais le checkout ne fournit aucun exécutable. [Manifeste évalué](https://github.com/SebastienElet/herdr-worktree-cleanup/blob/047704c327e77be7293fd75f0180a8185bb514f7/herdr-plugin.toml)

Avec une archive distribuée par Homebrew, Herdr mémorise le chemin du keg résolu au moment du lien. L’essai local avec deux kegs simulés a donc nécessité un nouveau `plugin link` après changement du lien `opt`. Cargo installe le binaire et laisse au consommateur le déploiement du manifeste. Les deux paquets npm 1.0.4 ont passé `npm audit signatures`, avec signatures de registre et attestations vérifiées. Le canal npm demande une double publication et une installation à lier dans Herdr. [Homebrew Bundle](https://docs.brew.sh/Brew-Bundle-and-Brewfile) · [Cargo 1.98.1](https://doc.rust-lang.org/1.98.1/cargo/commands/cargo-install.html) · [Vérification npm](https://docs.npmjs.com/cli/v11/commands/npm-audit/#audit-signatures)

## Suite d’implémentation

1. **Manifeste et vérifications.** Compiler avec Cargo en mode `--locked` et placer l’exécutable au chemin déclaré. La CI exécute les vérifications Rust sous Linux (`cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`) et le check final `ci`. Le job CI macOS a été retiré suite aux annulations faute de runner hébergé disponible ; `tests/herdr-install.sh` est conservé comme vérification locale sur macOS ARM64 à lancer avant une release ([Issue #35](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/35)).
2. **Publier les tags natifs.** Activer l’immuabilité des releases GitHub et publier une release de sources au commit validé de `main`, sans binaire joint. Vérifier la release avec `gh release verify vX.Y.Z --repo SebastienElet/herdr-worktree-cleanup`. La vérification de publication porte sur le tag et le commit. Dans Herdr, vérifier que le commit résolu correspond au commit publié et que la version déclarée correspond au tag. Les entrées de compilation sont épinglées et le binaire est produit par l’environnement local. [Releases immuables](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases) · [GitHub CLI](https://cli.github.com/manual/gh_release_verify)
3. **Retrait de la chaîne npm et migration `dotfiles`.** La chaîne de publication npm (`publish`, `package.json`, lanceur Node, script de build et tests de distribution npm) est retirée ; les paquets npm existants ne sont pas dépubliés ([Issue #35](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/35)). Côté `dotfiles`, l’installation du tag publié s’appuie sur `plugin install` et `plugin list --json` une fois Herdr et Rustup disponibles.

## Décision initiale

Le 2 novembre 2026, le traitement de `workspace.closed` est passé de TypeScript à Rust. Git refuse les checkouts modifiés, non suivis, verrouillés ou étrangers. Le handler filtre les événements sans worktree et les checkouts absents, non liés ou à HEAD détachée. Il exige un chemin de checkout absolu et écarte les surcharges Git propres au dépôt héritées du processus. Le statut de Git complète le diagnostic si l’inspection échoue sans message. Le parseur JSON itératif et la validation reprennent les diagnostics Bun 1.4.4 et Zod 4.6.7 capturés dans les tests. Le port conserve la protection des fichiers ignorés avant le nettoyage Docker, ainsi que `--docker-cleanup=off|stop`. Chaque commande Docker garde son délai de 15 secondes et sa terminaison forcée. Un échec Docker laisse le nettoyage Git se poursuivre. [Issue #13](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/13) · [Protection des fichiers ignorés](https://github.com/SebastienElet/herdr-worktree-cleanup/pull/20)

La distribution initiale associait un paquet npm de lancement Node et un paquet `darwin-arm64` épinglé à la même version. Le second contenait le manifeste, le binaire et les métadonnées de build avec empreinte SHA-256. Le workflow prévoyait la publication du paquet natif avant le lanceur avec provenance OIDC. La version 1.0.4 a servi de repli pendant la transition avant le retrait de la chaîne npm ([Issue #35](https://github.com/SebastienElet/herdr-worktree-cleanup/issues/35)). [ADR avant révision](https://github.com/SebastienElet/herdr-worktree-cleanup/blob/047704c327e77be7293fd75f0180a8185bb514f7/docs/adr/0001-native-rust-distribution.md)

## Écart accepté

Sébastien a explicitement accepté cette exception à la parité stricte le 2 novembre 2026 et demandé de conserver la borne de 4 096 niveaux.

Pour une valeur de `length` malformée comportant des tableaux imbriqués, la conversion est itérative et bornée à 4 096 niveaux. Au-delà, le handler retourne `failed: Maximum call stack size exceeded.` avec le code 1. Bun 1.4.4 refuse aussi une telle conversion selon sa pile disponible (premier refus observé localement à 4 763 niveaux). La borne s’applique à la conversion de `length`. Le parseur JSON traite la profondeur indépendamment.
