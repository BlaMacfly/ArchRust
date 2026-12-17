# Reconstitution du client Archonia dans ArchRust

## Objectif

Reproduire dans ArchRust le comportement observable du client Archonia 64 bits, en vérifiant chaque étape contre
l'exécutable, les données d'un vrai client et ArchCore. Cible : l'épisode 8, sans les ajouts propres à Archonia (guerre de
races, arène, tournois, failles, passe de combat, prestige, apparences, offre du jour de la boutique…). Les constats de
rétro-ingénierie distinguent ce qui est observé, supposé ou inconnu.

L'état détaillé, domaine par domaine, est tenu dans le [README](../README.md#état) ; les formats sont dans
[FORMATS.md](FORMATS.md). Cette page dit seulement où en est l'ensemble et ce qui reste.

## Où en est le client (17 décembre 2026)

| Domaine | État |
|---|---|
| Packs, modèles, textures, animations, sons du client | fait, vérifié sur les données du client |
| Connexion, sélection et création de personnage, entrée en jeu | fait, vérifié avec ArchCore (la connexion passe par le panneau d'ArchRust, par choix) |
| Monde : sol, objets, eau, herbe, ciel, ombres, effets | fait ; une partie reste à comparer en jeu avec Archonia |
| Personnages : corps, armures, armes en main, montures, métamorphoses | fait ; une partie reste à confirmer en jeu |
| Déplacement, combat, butin, mort, compétences, quêtes, PNJ, portails | fait, vérifié avec ArchCore |
| Groupes, guildes, amis, courrier, échange, maison des ventes, sièges, taxes | fait ; essais en jeu à terminer |
| Fenêtres d'origine (`UI_*.ini`) | fait pour les systèmes de l'épisode 8 |
| AddOns Lua, packs de ressources (images, modèles, sons, shaders) | fait (extensions d'ArchRust, sans équivalent dans Archonia) |

## Ce qui reste

1. **Essais en jeu.** Les lignes marquées 🟡 du README sont testées sans affichage ; chacune demande une partie réelle,
   souris en main, et une comparaison avec Archonia.
2. **Modèles glTF de personnages animés.** Un personnage remplacé par un pack est statique (les montures, elles, s'animent).
3. **Sons OGG et FLAC** dans les packs.
4. **Textes.** Toutes les langues ne couvrent pas tout ; les textes absents retombent sur la langue du client.

## Règles de travail

- Une affirmation sur Archonia s'appuie sur l'exécutable (adresse de la fonction) ou sur un fichier du client.
- Une étape livrée laisse un test, un état lisible dans le README et, si un format est en cause, une note dans `FORMATS.md`.
- Ce dépôt ne contient aucune donnée du jeu.
