# NCAA women’s coverage

The paper selector `--leagues ncaa_womens_basketball` uses the ESPN women’s
Division I basketball scoreboard and Kalshi’s `KXNCAAWBGAME` series. The
basketball sport group includes this league alongside the separate men’s
selector. Discovery requires matching teams, a unique scoreboard game on
the ticker date and explicit women’s game-winner language.

On Dec 28, 2026, the ESPN scoreboard listed Charleston at Virginia Tech at
19:00 UTC. Kalshi’s corresponding `KXNCAAWBGAME-26DEC28COFCVT-VT` contract
specified a Virginia Tech win. Kalshi also reported a final Yes settlement
for the Dec 27 LSU winner contract. The fixture checks the scheduled
identity and the women’s 10-minute quarter format.
[ESPN scoreboard](https://site.api.espn.com/apis/site/v2/sports/basketball/womens-college-basketball/scoreboard?dates=20261228&groups=50)
· [Kalshi market](https://api.elections.kalshi.com/trade-api/v2/markets/KXNCAAWBGAME-26DEC28COFCVT-VT)
· [Kalshi settlement](https://api.elections.kalshi.com/trade-api/v2/markets/KXNCAAWBGAME-26DEC27ALCNLSU-LSU)

Women’s basketball uses the Kalshi paper feed only. The checked Polymarket
`cwbb` market had a different abandonment deadline and void settlement
rule from Kalshi. Women’s hockey and soccer scoreboards returned no games
on the checked Dec 27–28 dates, and no compatible venue settlement
examples were verified for those leagues. Their paper selectors remain
unavailable.
[Polymarket listing](https://gamma-api.polymarket.com/events?series_id=10471)
