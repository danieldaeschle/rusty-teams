package dev.gpui.mobile;

import android.app.Dialog;
import android.app.NativeActivity;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.text.TextWatcher;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

/** NativeActivity with a UI-thread InputConnection for multistage IMEs. */
public class GpuiInputActivity extends NativeActivity {
    private InputProxy input;
    private Dialog signInDialog;
    private WebView signInWebView;
    private String signInMode = "";
    private boolean signInReported = false;
    private int safeTopPx = 0;
    private int safeBottomPx = 0;
    private final Handler actionHandler = new Handler(Looper.getMainLooper());
    private final Runnable actionPoller = new Runnable() {
        @Override public void run() {
            int action = nativeTakeAction();
            if (action == 1) {
                android.util.Log.i("rusty-teams-android", "actionPoller: opening personal sign-in");
                showSignInWebView("https://teams.live.com/v2/", "personal");
            } else if (action == 2) {
                android.util.Log.i("rusty-teams-android", "actionPoller: opening work sign-in");
                showSignInWebView("https://teams.cloud.microsoft/", "work");
            } else if (action == 3) {
                android.util.Log.i("rusty-teams-android", "actionPoller: clearing sign-in session");
                clearSignInSession();
            }
            actionHandler.postDelayed(this, 100);
        }
    };

    @Override protected void onCreate(Bundle state) {
        // NativeActivity's dlopen alone does not register JNI native methods.
        try {
            String library = getPackageManager().getActivityInfo(getComponentName(),
                    PackageManager.GET_META_DATA).metaData.getString("android.app.lib_name");
            if (library != null) System.loadLibrary(library);
        } catch (PackageManager.NameNotFoundException error) {
            throw new IllegalStateException(error);
        }
        super.onCreate(state);
        nativeSetDataDir(getFilesDir().getAbsolutePath());
        final float density = Math.max(1f, getResources().getDisplayMetrics().density);
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                safeTopPx = bars.top;
                safeBottomPx = bars.bottom;
                nativeSetSafeInsets(bars.top / density, bars.bottom / density);
            } else {
                safeTopPx = insets.getSystemWindowInsetTop();
                safeBottomPx = insets.getSystemWindowInsetBottom();
                nativeSetSafeInsets(safeTopPx / density, safeBottomPx / density);
            }
            return view.onApplyWindowInsets(insets);
        });
        decor.requestApplyInsets();
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_OVERLAY,
                    this::handleBackGesture);
        }
    }

    @Override protected void onResume() {
        super.onResume();
        actionHandler.removeCallbacks(actionPoller);
        actionHandler.postDelayed(actionPoller, 100);
    }

    @Override protected void onPause() {
        actionHandler.removeCallbacks(actionPoller);
        super.onPause();
    }

    private boolean consumeWebViewBack() {
        if (signInDialog != null && signInDialog.isShowing()) {
            if (signInWebView != null && signInWebView.canGoBack()) {
                signInWebView.goBack();
            } else {
                closeSignInWebView();
            }
            return true;
        }
        return false;
    }

    private void handleBackGesture() {
        if (consumeWebViewBack()) return;
        if (!nativeOnBackPressed()) {
            moveTaskToBack(true);
        }
    }

    @Override public void onBackPressed() {
        if (consumeWebViewBack()) return;
        if (!nativeOnBackPressed()) {
            super.onBackPressed();
        }
    }

    private void showSignInWebView(String startUrl, String mode) {
        runOnUiThread(() -> {
            closeSignInWebView();
            signInMode = mode;
            signInReported = false;

            float density = Math.max(1f, getResources().getDisplayMetrics().density);
            LinearLayout container = new LinearLayout(this);
            container.setOrientation(LinearLayout.VERTICAL);
            container.setBackgroundColor(Color.parseColor("#161618"));
            container.setPadding(0, safeTopPx, 0, safeBottomPx);

            LinearLayout bar = new LinearLayout(this);
            bar.setOrientation(LinearLayout.HORIZONTAL);
            bar.setGravity(Gravity.CENTER_VERTICAL);
            bar.setBackgroundColor(Color.parseColor("#1F1F22"));
            int padH = Math.round(14 * density);
            int padV = Math.round(8 * density);
            bar.setPadding(padH, padV, padH, padV);

            TextView title = new TextView(this);
            title.setText("personal".equals(mode)
                    ? "Sign in · Personal (Teams Free)"
                    : "Sign in · Work / School");
            title.setTextColor(Color.parseColor("#F2F2F5"));
            title.setTextSize(15f);
            LinearLayout.LayoutParams titleParams = new LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
            bar.addView(title, titleParams);

            Button closeBtn = new Button(this);
            closeBtn.setText("Close");
            closeBtn.setAllCaps(false);
            closeBtn.setTextColor(Color.parseColor("#FFFFFF"));
            closeBtn.setBackgroundColor(Color.parseColor("#3A261A"));
            closeBtn.setOnClickListener(v -> closeSignInWebView());
            bar.addView(closeBtn);

            WebView webView = new WebView(this);
            WebSettings settings = webView.getSettings();
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(true);
            settings.setDatabaseEnabled(true);
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
            settings.setSupportZoom(true);
            settings.setBuiltInZoomControls(true);
            settings.setDisplayZoomControls(false);
            // Teams web rejects mobile/Android UAs with a "Download the mobile app" wall.
            // Use a desktop Chrome UA so both personal and work sign-in render cleanly.
            String defaultUa = settings.getUserAgentString();
            String chromeVersion = "131.0.0.0";
            int chromeIdx = defaultUa.indexOf("Chrome/");
            if (chromeIdx >= 0) {
                int endIdx = defaultUa.indexOf(' ', chromeIdx);
                if (endIdx < 0) endIdx = defaultUa.length();
                chromeVersion = defaultUa.substring(chromeIdx + 7, endIdx);
            }
            settings.setUserAgentString(
                    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"
                    + chromeVersion + " Safari/537.36");
            CookieManager.getInstance().setAcceptCookie(true);
            CookieManager.getInstance().setAcceptThirdPartyCookies(webView, true);

            webView.setWebViewClient(new WebViewClient() {
                @Override public boolean shouldOverrideUrlLoading(
                        WebView view, WebResourceRequest request) {
                    Uri uri = request.getUrl();
                    String scheme = uri.getScheme();
                    return !("https".equalsIgnoreCase(scheme) || "http".equalsIgnoreCase(scheme));
                }

                @Override public void onPageFinished(WebView view, String url) {
                    if (url == null || signInReported) return;
                    Uri uri = Uri.parse(url);
                    String host = uri.getHost() == null ? "" : uri.getHost().toLowerCase();
                    boolean isTeamsHost = host.equals("teams.live.com")
                            || host.endsWith(".teams.live.com")
                            || host.equals("teams.cloud.microsoft")
                            || host.endsWith(".teams.cloud.microsoft")
                            || host.equals("teams.microsoft.com");
                    if (!isTeamsHost) return;
                    // Only accept a real signed-in MSAL account record (with username/homeAccountId).
                    // Never match bare "msal" key names (Teams writes msal.version before login),
                    // and never read or log access/refresh token values.
                    view.evaluateJavascript(
                            "(function(){try{"
                            + "for(var i=0;i<localStorage.length;i++){"
                            + "var k=localStorage.key(i);"
                            + "if(!k)continue;"
                            + "var v=localStorage.getItem(k);"
                            + "if(!v||v[0]!=='{')continue;"
                            + "try{var o=JSON.parse(v);"
                            + "if(o&&o.homeAccountId&&o.username){"
                            + "var name=(o.name&&o.name.trim())?o.name.trim():'';"
                            + "var user=String(o.username).trim();"
                            + "if(user)return name&&name!==user?(name+' ('+user+')'):user;"
                            + "}}catch(e){}}"
                            + "return '';"
                            + "}catch(e){return '';}})()",
                            result -> {
                                String label = "";
                                if (result != null && result.length() >= 2
                                        && result.startsWith("\"") && result.endsWith("\"")) {
                                    label = result.substring(1, result.length() - 1)
                                            .replace("\\\"", "\"")
                                            .replace("\\\\", "\\")
                                            .trim();
                                }
                                if (!label.isEmpty() && !signInReported) {
                                    signInReported = true;
                                    CookieManager.getInstance().flush();
                                    nativeOnSignInResult(signInMode, true, host, label);
                                    title.setText("Connected · " + label);
                                    actionHandler.postDelayed(
                                            GpuiInputActivity.this::closeSignInWebView, 900);
                                }
                            });
                }
            });

            container.addView(bar, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            container.addView(webView, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

            Dialog dialog = new Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar);
            dialog.setContentView(container, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
            dialog.setOnKeyListener((d, keyCode, event) -> {
                if (keyCode == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                    if (signInWebView != null && signInWebView.canGoBack()) {
                        signInWebView.goBack();
                    } else {
                        closeSignInWebView();
                    }
                    return true;
                }
                return false;
            });
            dialog.setOnDismissListener(d -> {
                if (signInWebView != null) {
                    signInWebView.stopLoading();
                    signInWebView.destroy();
                    signInWebView = null;
                }
                signInDialog = null;
            });
            if (dialog.getWindow() != null) {
                dialog.getWindow().setLayout(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT);
                dialog.getWindow().setSoftInputMode(
                        android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
            }

            signInDialog = dialog;
            signInWebView = webView;
            dialog.show();
            webView.loadUrl(startUrl);
            android.util.Log.i("rusty-teams-android", "sign-in dialog shown for " + mode);
        });
    }

    private void closeSignInWebView() {
        runOnUiThread(() -> {
            if (signInDialog != null) {
                Dialog d = signInDialog;
                signInDialog = null;
                if (d.isShowing()) d.dismiss();
            } else if (signInWebView != null) {
                signInWebView.stopLoading();
                signInWebView.destroy();
                signInWebView = null;
            }
        });
    }

    private void clearSignInSession() {
        runOnUiThread(() -> {
            closeSignInWebView();
            CookieManager.getInstance().removeAllCookies(null);
            CookieManager.getInstance().flush();
            WebStorage.getInstance().deleteAllData();
        });
    }

    public void gpuiShowKeyboard(int keyboardType, long session) {
        runOnUiThread(() -> {
            if (input == null) {
                input = new InputProxy();
                input.setAlpha(0f);
                input.setPadding(0, 0, 0, 0);
                addContentView(input, new ViewGroup.LayoutParams(1, 1));
            }
            input.reset(session);
            int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            switch (keyboardType) {
                case 1: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS; break;
                case 2: type = InputType.TYPE_CLASS_PHONE; break;
                case 3: type = InputType.TYPE_CLASS_NUMBER; break;
                case 4: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI; break;
                case 5: type = InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_FLAG_DECIMAL; break;
            }
            input.setInputType(type);
            input.setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI);
            input.requestFocus();
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.restartInput(input);
            imm.showSoftInput(input, InputMethodManager.SHOW_IMPLICIT);
        });
    }

    public void gpuiHideKeyboard(long session) {
        runOnUiThread(() -> {
            if (input == null) return;
            input.reset(session);
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.hideSoftInputFromWindow(input.getWindowToken(), 0);
            input.clearFocus();
        });
    }

    public void gpuiResetComposition(long session) {
        runOnUiThread(() -> {
            if (input == null) return;
            input.reset(session);
            ((InputMethodManager) getSystemService(INPUT_METHOD_SERVICE)).restartInput(input);
        });
    }

    private final class InputProxy extends EditText {
        private long session;
        private int depth;
        private boolean marked;

        InputProxy() {
            super(GpuiInputActivity.this);
            addTextChangedListener(new TextWatcher() {
                public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
                public void onTextChanged(CharSequence s, int start, int before, int count) {}
                public void afterTextChanged(Editable text) {
                    // Hardware keyboards edit the widget directly, outside its
                    // InputConnection. IME mutations are batched by depth below.
                    if (depth == 0) { depth++; endEdit(); }
                }
            });
        }

        @Override public boolean onKeyDown(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_DEL && getText().length() == 0 && !marked) {
                nativeIme(session, 3, "", 1, 0);
                return true;
            }
            return super.onKeyDown(code, event);
        }

        void reset(long nextSession) {
            depth++;
            getText().clear();
            marked = false;
            session = nextSession;
            depth = 0;
        }

        private void endEdit() {
            if (--depth != 0) return;
            Editable text = getText();
            boolean composing = BaseInputConnection.getComposingSpanStart(text) >= 0;
            if (composing || marked || text.length() > 0) {
                nativeIme(session, composing ? 0 : 1, text.toString(),
                        Math.max(0, Selection.getSelectionStart(text)),
                        Math.max(0, Selection.getSelectionEnd(text)));
                marked = composing;
                if (!composing) {
                    depth++;
                    text.clear();
                    depth--;
                }
            }
        }

        @Override public boolean onKeyPreIme(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                nativeIme(session, 5, "", 0, 0);
            }
            return super.onKeyPreIme(code, event);
        }

        @Override public InputConnection onCreateInputConnection(EditorInfo info) {
            InputConnection connection = super.onCreateInputConnection(info);
            if (connection == null) return null;
            final long connectionSession = session;
            return new InputConnectionWrapper(connection, false) {
                @Override public boolean beginBatchEdit() {
                    if (connectionSession != session) return false;
                    depth++;
                    return super.beginBatchEdit();
                }
                @Override public boolean endBatchEdit() {
                    if (connectionSession != session) return false;
                    boolean result = super.endBatchEdit();
                    if (depth > 0) endEdit();
                    return result;
                }
                @Override public boolean setComposingText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setComposingRegion(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingRegion(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean finishComposingText() {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.finishComposingText(); }
                    finally { endEdit(); }
                }
                @Override public boolean commitText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.commitText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setSelection(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setSelection(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingText(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeIme(session, 2, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingText(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeIme(session, 3, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingTextInCodePoints(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean sendKeyEvent(KeyEvent event) {
                    if (connectionSession != session) return false;
                    if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) deleteSurroundingText(1, 0);
                        return true;
                    }
                    if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) commitText("\n", 1);
                        return true;
                    }
                    return super.sendKeyEvent(event);
                }
                @Override public boolean performEditorAction(int action) {
                    if (connectionSession != session) return false;
                    if (action == EditorInfo.IME_ACTION_DONE) {
                        finishComposingText();
                        nativeIme(session, 4, "", 0, 0);
                        return true;
                    }
                    return commitText("\n", 1);
                }
            };
        }
    }

    private static native void nativeIme(long session, int kind, String text, int start, int end);
    private static native boolean nativeOnBackPressed();
    private static native void nativeSetSafeInsets(float topDp, float bottomDp);
    private static native void nativeSetDataDir(String path);
    private static native int nativeTakeAction();
    private static native void nativeOnSignInResult(String mode, boolean ok, String host, String label);
}
