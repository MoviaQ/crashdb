# 0003: Odtwarzacz nagranych zdarzeń zamiast wizualizatora na żywo

Data: 2026-12-20 · Status: przyjęta

## Kontekst

Plan MVP zakładał wizualizator połączony na żywo z działającą bazą (HTTP i
WebSocket). Pierwsza wersja ma pokazać główną obietnicę także osobie spoza IT,
w mniej niż minutę.

## Rozważane

1. **Tylko nagranie terminala.** Prawie darmowe, ale czytelne głównie dla
   programistów.
2. **Odtwarzacz nagranych zdarzeń.** Silnik zapisuje dziennik zdarzeń, a
   strona internetowa odtwarza go krok po kroku. Nie łączy się z bazą.
3. **Wizualizator na żywo.** Największe wrażenie, ale wymaga serwera,
   ciągłego przesyłania zdarzeń i obsługi zerwanego połączenia.

## Decyzja

Opcja 2. Silnik zapisuje dziennik zdarzeń (transakcje, zapisy stron, WAL,
awaria, kolejne kroki odzyskiwania) do pliku. Statyczna strona odtwarza go z
przyciskami „dalej” i „wstecz” i pokazuje drzewo, strony i WAL. Strona leży
na GitHub Pages, z linkiem w README. Nagranie terminala powstaje jako dodatek.

## Dlaczego

- Prawie ten sam efekt co wersja na żywo, bez serwera i połączeń.
- Każdy otworzy demo z linku, bez instalowania czegokolwiek.
- Dziennik zdarzeń pomaga szukać błędów: nieudany test awarii da się
  odtworzyć krok po kroku.
- Najmocniejszy pokaz to prawdziwy scenariusz z testów awarii w CI, a nie
  przygotowany pokaz.

## Koszt i ograniczenia

- Nie ma przycisku „ubij teraz” na żywo; pokazujemy nagrane awarie.
- Format dziennika zdarzeń staje się kontraktem między silnikiem a stroną.
- Wersję na żywo można dołożyć później na tym samym dzienniku zdarzeń.
- Technologia strony (React + TypeScript czy czysty JavaScript) do
  ustalenia przy etapie wizualizatora.
