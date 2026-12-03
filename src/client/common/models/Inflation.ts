/**
 * Annualized inflation averaged over the stored CPI history, served by
 * `GET /api/inflation` for the projection chart's auto goal configuration.
 */
export interface JSONAverageInflation {
  /**
   * Year-over-year multiplier — `1.025` means 2.5% a year. Same encoding as
   * `ProjectionChartConfiguration.year_over_year_inflation`, so the client
   * can drop it in without converting.
   */
  year_over_year_inflation: number;
  /** First month (`YYYY-MM`) the average spans. */
  from: string;
  /** Last month (`YYYY-MM`) the average spans — the latest stored observation. */
  to: string;
  series_id: string;
}
