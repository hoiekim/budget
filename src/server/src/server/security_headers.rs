//! Baseline security headers stamped on every API response.

pub const SECURITY_HEADERS: [(&str, &str); 5] = [
    ("X-Content-Type-Options", "nosniff"),
    ("X-Frame-Options", "DENY"),
    ("X-XSS-Protection", "1; mode=block"),
    ("Referrer-Policy", "strict-origin-when-cross-origin"),
    (
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' https://cdn.plaid.com; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' https://*.plaid.com; frame-src https://cdn.plaid.com; font-src 'self' data:; object-src 'none'; base-uri 'self'",
    ),
];

/// `SECURITY_HEADERS` and HSTS: what a response a route produced, and a client file, carry.
pub fn response_security_headers() -> impl Iterator<Item = (&'static str, &'static str)> {
    SECURITY_HEADERS.into_iter().chain([(
        "Strict-Transport-Security",
        "max-age=31536000; includeSubDomains",
    )])
}
