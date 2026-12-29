package io.github.stakova.nadavoria;

import android.app.Activity;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * The site's own sign-in page, as it is: nothing is injected and the browser says who it is. It ends
 * with the cookies that Rust waits for, or with null. What the WebView kept is deleted.
 */
public final class SignIn extends Activity {
    static final String SITE = "site";
    private static final int YOUTUBE = 0;
    // As in src/signin.rs and src/spotify.rs.
    private static final String MUSIC = "https://music.youtube.com";
    private static final String YOUTUBE_START = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
    private static final String SPOTIFY = "https://open.spotify.com/";
    private static final String SPOTIFY_START = "https://accounts.spotify.com/login?continue=https%3A%2F%2Fopen.spotify.com%2F";

    private int site;
    private boolean told;
    private WebView web;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        if (Bridge.app == null) {
            // Android brought this screen back in a new process, where nobody waits for it.
            told = true;
            finish();
            return;
        }
        site = getIntent().getIntExtra(SITE, YOUTUBE);

        Button close = new Button(this, null, android.R.attr.borderlessButtonStyle);
        close.setText("✕");
        close.setContentDescription("Close");
        close.setOnClickListener(v -> finish());
        TextView address = new TextView(this);
        address.setTextColor(Color.WHITE);
        address.setSingleLine(true);
        LinearLayout bar = new LinearLayout(this);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        int touch = Math.round(48 * getResources().getDisplayMetrics().density);
        bar.addView(close, touch, touch);
        bar.addView(address);
        LinearLayout all = new LinearLayout(this);
        all.setOrientation(LinearLayout.VERTICAL);
        all.addView(bar);
        all.setOnApplyWindowInsetsListener(SignIn::pad);
        setContentView(all);

        try {
            web = new WebView(this);
        } catch (RuntimeException e) {
            Log.w(Bridge.TAG, "there is no WebView", e);
            finish();
            return;
        }
        all.addView(web, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        WebSettings s = web.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        // The sign-in passes between Google's sites, as it does in a desktop browser.
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, true);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                // No app links and no plain http.
                return !"https".equals(request.getUrl().getScheme());
            }

            @Override
            public void doUpdateVisitedHistory(WebView view, String url, boolean reload) {
                String host = Uri.parse(url).getHost();
                address.setText(host == null ? "" : host);
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                arrived(url);
            }

            @Override
            public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
                finish();
                return true;
            }
        });
        String start = site == YOUTUBE ? YOUTUBE_START : SPOTIFY_START;
        CookieManager.getInstance().removeAllCookies(done -> {
            if (web != null) {
                web.loadUrl(start);
            }
        });
    }

    @SuppressWarnings("deprecation") // the older names, for Android before 11
    private static WindowInsets pad(View v, WindowInsets in) {
        if (Build.VERSION.SDK_INT >= 30) {
            Insets i = in.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout()
                    | WindowInsets.Type.ime());
            v.setPadding(i.left, i.top, i.right, i.bottom);
        } else {
            v.setPadding(in.getSystemWindowInsetLeft(), in.getSystemWindowInsetTop(),
                    in.getSystemWindowInsetRight(), in.getSystemWindowInsetBottom());
        }
        return in;
    }

    private void arrived(String url) {
        boolean youtube = site == YOUTUBE;
        if (told || !(youtube ? url.equals(MUSIC) || url.startsWith(MUSIC + "/") : url.startsWith(SPOTIFY))) {
            return;
        }
        String all = CookieManager.getInstance().getCookie(youtube ? MUSIC : SPOTIFY);
        if (all == null) {
            return;
        }
        for (String pair : all.split(";")) {
            int eq = pair.indexOf('=');
            if (eq < 0 || eq == pair.length() - 1) {
                continue;
            }
            String name = pair.substring(0, eq).trim();
            // YouTube: one that can sign a request (account.rs); the whole header goes on.
            if (youtube && (name.equals("SAPISID") || name.equals("__Secure-1PAPISID")
                    || name.equals("__Secure-3PAPISID"))) {
                tell(all);
                return;
            }
            if (!youtube && name.equals("sp_dc")) {
                tell(pair.substring(eq + 1).trim());
                return;
            }
        }
    }

    private void tell(String cookies) {
        told = true;
        Bridge.signedIn(site, cookies);
        finish();
    }

    /** Cookies, storage and whatever else a page left. */
    static void clear() {
        CookieManager.getInstance().removeAllCookies(null);
        CookieManager.getInstance().flush();
        WebStorage.getInstance().deleteAllData();
    }

    @Override
    @SuppressWarnings("deprecation") // still what a back gesture calls unless an app opts into the newer way
    public void onBackPressed() {
        if (web != null && web.canGoBack()) {
            web.goBack();
        } else {
            super.onBackPressed();
        }
    }

    @Override
    protected void onDestroy() {
        if (isFinishing() && Bridge.app != null) {
            if (!told) {
                told = true;
                Bridge.signedIn(site, null);
            }
            if (web != null) {
                web.clearCache(true);
                clear();
            }
        }
        if (web != null) {
            ((LinearLayout) web.getParent()).removeView(web);
            web.destroy();
            web = null;
        }
        super.onDestroy();
    }
}
